//! Windows loopback listeners for native OAuth callbacks.

mod listener;
pub use listener::{ListenerIdentity, owned_loopback_listener};

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::windows::io::AsRawSocket as _;

use tokio::net::{TcpListener, TcpSocket};
use windows_sys::Win32::Networking::WinSock::{
    SO_EXCLUSIVEADDRUSE, SOCKET_ERROR, SOL_SOCKET, WSAGetLastError, setsockopt,
};

/// Bind an ephemeral, exclusively owned loopback port, with IPv6 fallback.
pub fn bind_exclusive_loopback() -> io::Result<TcpListener> {
    bind_exclusive_loopback_for(Ipv4Addr::LOCALHOST.into())
        .or_else(|_| bind_exclusive_loopback_for(Ipv6Addr::LOCALHOST.into()))
}

/// Bind the same literal loopback interface that the native client registered, on a fresh port.
pub fn bind_exclusive_loopback_for(ip: IpAddr) -> io::Result<TcpListener> {
    if ip != Ipv4Addr::LOCALHOST && ip != Ipv6Addr::LOCALHOST {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let socket = if ip.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    let enabled = 1_i32;
    // SAFETY: the socket owns the handle throughout this call. The buffer is a Windows
    // BOOL and the byte length matches it. WinSock reads it only during setsockopt.
    let result = unsafe {
        setsockopt(
            socket.as_raw_socket() as usize,
            SOL_SOCKET,
            SO_EXCLUSIVEADDRUSE,
            std::ptr::from_ref(&enabled).cast(),
            size_of_val(&enabled) as i32,
        )
    };
    if result == SOCKET_ERROR {
        // SAFETY: reads this thread's last WinSock error immediately after setsockopt.
        return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
    }
    socket.bind(SocketAddr::new(ip, 0))?;
    socket.listen(8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Networking::WinSock::getsockopt;

    #[tokio::test]
    async fn oauth_loopback_sockets_have_exclusive_address_use() {
        for ip in [
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
        ] {
            let listener = bind_exclusive_loopback_for(ip).unwrap();
            let address = listener.local_addr().unwrap();
            assert_eq!(address.ip(), ip);
            assert_ne!(address.port(), 0);
            let mut value = 0_i32;
            let mut len = size_of_val(&value) as i32;
            // SAFETY: the listener owns the socket, and the supplied output buffer and
            // in/out length remain valid and exclusive for this call.
            let result = unsafe {
                getsockopt(
                    listener.as_raw_socket() as usize,
                    SOL_SOCKET,
                    SO_EXCLUSIVEADDRUSE,
                    std::ptr::from_mut(&mut value).cast(),
                    &mut len,
                )
            };
            assert_eq!(result, 0);
            assert_eq!(len as usize, size_of_val(&value));
            assert_ne!(value, 0);
        }
    }
}
