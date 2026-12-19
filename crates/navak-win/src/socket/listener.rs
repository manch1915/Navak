//! Confirm the kernel's current listeners for exactly one reviewed loopback endpoint.

use super::{IpAddr, Ipv4Addr, Ipv6Addr};
use crate::{Job, pipe_peer::PeerProcess};
use std::mem::{offset_of, size_of};
use windows_sys::Win32::{
    Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR},
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP6ROW_OWNER_MODULE, MIB_TCP6TABLE_OWNER_MODULE,
        MIB_TCPROW_OWNER_MODULE, MIB_TCPTABLE_OWNER_MODULE, TCP_TABLE_OWNER_MODULE_LISTENER,
    },
    Networking::WinSock::{AF_INET, AF_INET6},
};

/// An opaque identity for comparing the same listeners before and after a browser operation.
#[derive(Clone, PartialEq, Eq)]
pub struct ListenerIdentity(Vec<(IpAddr, u32, i64)>);

impl std::fmt::Debug for ListenerIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ListenerIdentity").finish_non_exhaustive()
    }
}

struct Table {
    words: Vec<u64>,
    used: usize,
}
impl Table {
    fn read(family: u16) -> Option<Self> {
        let mut bytes = 0;
        // SAFETY: the sizing call has no output buffer; the length pointer is writable.
        let status = unsafe {
            GetExtendedTcpTable(
                std::ptr::null_mut(),
                &mut bytes,
                0,
                u32::from(family),
                TCP_TABLE_OWNER_MODULE_LISTENER,
                0,
            )
        };
        if status != ERROR_INSUFFICIENT_BUFFER || !(4..=8 * 1024 * 1024).contains(&bytes) {
            return None;
        }
        let mut words = vec![0u64; (bytes as usize).div_ceil(size_of::<u64>())];
        // SAFETY: both ABI tables require at most u64 alignment and the allocation
        // holds the entire byte length supplied to this call.
        let status = unsafe {
            GetExtendedTcpTable(
                words.as_mut_ptr().cast(),
                &mut bytes,
                0,
                u32::from(family),
                TCP_TABLE_OWNER_MODULE_LISTENER,
                0,
            )
        };
        let used = bytes as usize;
        (status == NO_ERROR && used >= 4 && used <= words.len() * size_of::<u64>())
            .then_some(Self { words, used })
    }

    // SAFETY: R must be the all-integer Win32 row corresponding to the requested
    // address family. The offset is the SDK table's actual first-row offset.
    unsafe fn rows<R>(&self, offset: usize) -> Option<&[R]> {
        let count = *self.words.first()? as u32 as usize;
        if count == 0 {
            return Some(&[]);
        }
        let end = offset.checked_add(size_of::<R>().checked_mul(count)?)?;
        if end > self.used
            || !offset.is_multiple_of(align_of::<R>())
            || align_of::<R>() > align_of::<u64>()
        {
            return None;
        }
        // SAFETY: the caller selected the SDK type, the table is aligned and the
        // entire initialized row span was checked against the returned byte count.
        Some(unsafe {
            std::slice::from_raw_parts(self.words.as_ptr().cast::<u8>().add(offset).cast(), count)
        })
    }
}

fn snapshot(v4: bool, v6: bool, port: u16) -> Option<ListenerIdentity> {
    let mut result = Vec::new();
    let mut add = |address: IpAddr, raw_port: u32, pid: u32, timestamp: i64| -> Option<()> {
        if u16::from_be(raw_port as u16) != port {
            return Some(());
        }
        let matches = match address {
            IpAddr::V4(ip) => v4 && (ip == Ipv4Addr::LOCALHOST || ip.is_unspecified()),
            // An IPv6 wildcard can accept IPv4 connections on a dual-stack socket.
            IpAddr::V6(ip) => {
                ip.is_unspecified()
                    || (v6 && ip == Ipv6Addr::LOCALHOST)
                    || (v4 && ip.to_ipv4_mapped() == Some(Ipv4Addr::LOCALHOST))
            }
        };
        if matches {
            if pid == 0
                || timestamp <= 0
                || result.len() >= 4
                || result.iter().any(|(ip, _, _)| *ip == address)
            {
                return None;
            }
            result.push((address, pid, timestamp));
        }
        Some(())
    };
    if v4 {
        let table = Table::read(AF_INET)?;
        // SAFETY: the table was filled for AF_INET with OWNER_MODULE_LISTENER.
        let rows = unsafe {
            table.rows::<MIB_TCPROW_OWNER_MODULE>(offset_of!(MIB_TCPTABLE_OWNER_MODULE, table))?
        };
        for row in rows {
            add(
                Ipv4Addr::from(row.dwLocalAddr.to_ne_bytes()).into(),
                row.dwLocalPort,
                row.dwOwningPid,
                row.liCreateTimestamp,
            )?;
        }
    }
    let table = Table::read(AF_INET6)?;
    // SAFETY: the table was filled for AF_INET6 with OWNER_MODULE_LISTENER.
    let rows = unsafe {
        table.rows::<MIB_TCP6ROW_OWNER_MODULE>(offset_of!(MIB_TCP6TABLE_OWNER_MODULE, table))?
    };
    for row in rows {
        add(
            Ipv6Addr::from(row.ucLocalAddr).into(),
            row.dwLocalPort,
            row.dwOwningPid,
            row.liCreateTimestamp,
        )?;
    }
    result.sort_unstable();
    (!result.is_empty()).then_some(ListenerIdentity(result))
}

/// Verifies that every listener able to accept this local origin belongs to the
/// reviewed server's job. Only its opaque identity leaves this function. Missing
/// permissions, conflicting listeners or changing kernel snapshots fail closed.
pub fn owned_loopback_listener(job: &Job, host: &str, port: u16) -> Option<ListenerIdentity> {
    let (v4, v6) = match host {
        "127.0.0.1" => (true, false),
        "[::1]" => (false, true),
        name if name == "localhost" || name.ends_with(".localhost") => (true, true),
        _ => return None,
    };
    if port == 0 {
        return None;
    }
    let first = snapshot(v4, v6, port)?;
    let mut owners = Vec::with_capacity(first.0.len());
    for (_, pid, _) in &first.0 {
        let peer = PeerProcess::open(*pid).ok()?;
        if !peer.is_in(job).ok()? {
            return None;
        }
        owners.push(peer);
    }
    let stable =
        snapshot(v4, v6, port)? == first && owners.iter().all(|p| p.is_running().unwrap_or(false));
    stable.then_some(first)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_real_listener_outside_the_server_job_is_refused() {
        let socket = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = socket.local_addr().unwrap().port();
        let found = snapshot(true, false, port).unwrap();
        assert!(found.0.iter().any(|(_, pid, _)| *pid == std::process::id()));
        let job = crate::pipe_peer::new_agent_job(None).unwrap();
        assert!(owned_loopback_listener(&job, "127.0.0.1", port).is_none());
    }
}
