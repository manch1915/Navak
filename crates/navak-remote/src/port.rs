//! The port to the network side. The listener (WebSocket on loopback, see `WIRING.md`)
//! implements it; the core calls it when a device loses its rights so that open
//! connections close at once instead of at their next call.

use std::collections::BTreeMap;
use std::io;
use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use crate::device::DeviceId;

/// Each authenticated connection holds one slot, including while its grant is rechecked.
const MAX_CONNECTIONS_PER_DEVICE: usize = 4;

/// Open connections of remote devices.
pub trait ConnectionPort: Send + Sync {
    /// Close every open connection of `device`. Returns how many were closed.
    fn close_device(&self, device: &DeviceId) -> usize;
    /// Close every open remote connection ("revoke all").
    fn close_all(&self) -> usize;
}

/// No listener: nothing to close.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoConnections;

impl ConnectionPort for NoConnections {
    fn close_device(&self, _device: &DeviceId) -> usize {
        0
    }

    fn close_all(&self) -> usize {
        0
    }
}

/// Sockets already accepted by the transport. Closing a device interrupts reads
/// and writes even when its connection is idle.
#[derive(Debug, Default)]
pub struct SocketConnections {
    open: Mutex<BTreeMap<DeviceId, Vec<Weak<TcpStream>>>>,
}

/// Keep this registration for the lifetime of the accepted connection.
#[must_use]
pub struct SocketRegistration {
    registry: Arc<SocketConnections>,
    device: DeviceId,
    socket: Arc<TcpStream>,
}

impl SocketConnections {
    /// Track an authenticated socket, then recheck the persisted grant before
    /// serving it. A concurrent revocation either reaches the registry or is
    /// already visible to the recheck. Register once per connection and hold the
    /// guard through its last response. A full device returns `WouldBlock` before
    /// the recheck or any socket operation.
    pub fn register(
        self: &Arc<Self>,
        device: &DeviceId,
        socket: &TcpStream,
        still_authorized: impl FnOnce() -> bool,
    ) -> io::Result<Option<SocketRegistration>> {
        let socket = {
            let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
            if open
                .get(device)
                .is_some_and(|entries| entries.len() >= MAX_CONNECTIONS_PER_DEVICE)
            {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let socket = Arc::new(socket.try_clone()?);
            open.entry(device.clone())
                .or_default()
                .push(Arc::downgrade(&socket));
            socket
        };
        let registration = SocketRegistration {
            registry: Arc::clone(self),
            device: device.clone(),
            socket,
        };
        if still_authorized() {
            Ok(Some(registration))
        } else {
            let _ = registration.socket.shutdown(Shutdown::Both);
            Ok(None)
        }
    }
}

impl Drop for SocketRegistration {
    fn drop(&mut self) {
        let mut open = self
            .registry
            .open
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(entries) = open.get_mut(&self.device) {
            let this = Arc::downgrade(&self.socket);
            entries.retain(|entry| !entry.ptr_eq(&this));
            if entries.is_empty() {
                open.remove(&self.device);
            }
        }
    }
}

fn disconnect(sockets: impl Iterator<Item = Weak<TcpStream>>) -> usize {
    sockets
        .filter_map(|socket| socket.upgrade())
        .filter(|socket| socket.shutdown(Shutdown::Both).is_ok())
        .count()
}

impl ConnectionPort for SocketConnections {
    fn close_device(&self, device: &DeviceId) -> usize {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        disconnect(open.remove(device).into_iter().flatten())
    }

    fn close_all(&self) -> usize {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        disconnect(std::mem::take(&mut *open).into_values().flatten())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Barrier;
    use std::thread;
    use std::time::Duration;

    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let peer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        (listener.accept().unwrap().0, peer)
    }

    #[test]
    fn concurrent_registrations_are_limited_per_device() {
        let registry = Arc::new(SocketConnections::default());
        let device = DeviceId::parse(&"1".repeat(32)).unwrap();
        let other = DeviceId::parse(&"2".repeat(32)).unwrap();
        let mut sockets: Vec<_> = (0..2 * MAX_CONNECTIONS_PER_DEVICE)
            .map(|_| pair())
            .collect();
        let start = Barrier::new(sockets.len());
        let admitted = thread::scope(|scope| {
            let workers: Vec<_> = sockets
                .iter()
                .map(|(socket, _)| {
                    scope.spawn(|| {
                        start.wait();
                        registry.register(&device, socket, || true)
                    })
                })
                .collect();
            workers
                .into_iter()
                .filter_map(|worker| match worker.join().unwrap() {
                    Ok(registration) => Some(registration.unwrap()),
                    Err(error) => {
                        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
                        None
                    }
                })
                .collect::<Vec<_>>()
        });
        assert_eq!(admitted.len(), MAX_CONNECTIONS_PER_DEVICE);

        let (socket, peer) = pair();
        let full = registry.register(&device, &socket, || panic!("rechecked a full device"));
        assert!(matches!(full, Err(err) if err.kind() == io::ErrorKind::WouldBlock));
        let other_guard = registry
            .register(&other, &socket, || true)
            .unwrap()
            .unwrap();
        sockets.push((socket, peer));
        for (socket, peer) in &mut sockets {
            socket.write_all(b"x").unwrap();
            let mut byte = [0];
            peer.read_exact(&mut byte).unwrap();
            assert_eq!(byte, *b"x");
        }
        drop(admitted);
        drop(other_guard);
        assert!(registry.open.lock().unwrap().is_empty());
    }

    #[test]
    fn dropping_or_revoking_registrations_releases_their_slots() {
        let registry = Arc::new(SocketConnections::default());
        let device = DeviceId::parse(&"1".repeat(32)).unwrap();
        let sockets: Vec<_> = (0..MAX_CONNECTIONS_PER_DEVICE).map(|_| pair()).collect();
        let mut guards: Vec<_> = sockets
            .iter()
            .map(|(socket, _)| {
                registry
                    .register(&device, socket, || true)
                    .unwrap()
                    .unwrap()
            })
            .collect();
        drop(guards.pop().unwrap());
        let (denied, mut peer) = pair();
        assert!(
            registry
                .register(&device, &denied, || false)
                .unwrap()
                .is_none()
        );
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        let (socket, _peer) = pair();
        guards.push(
            registry
                .register(&device, &socket, || true)
                .unwrap()
                .unwrap(),
        );
        assert_eq!(registry.close_device(&device), MAX_CONNECTIONS_PER_DEVICE);

        let (new_socket, _new_peer) = pair();
        let guard = registry
            .register(&device, &new_socket, || true)
            .unwrap()
            .unwrap();
        drop(guards);
        assert_eq!(registry.close_device(&device), 1);
        drop(guard);
        assert!(registry.open.lock().unwrap().is_empty());
    }

    #[test]
    fn closing_a_device_interrupts_only_its_registered_sockets() {
        let registry = Arc::new(SocketConnections::default());
        let first = DeviceId::parse(&"1".repeat(32)).unwrap();
        let second = DeviceId::parse(&"2".repeat(32)).unwrap();
        let (left, mut left_peer) = pair();
        let (right, mut right_peer) = pair();
        let (mut other, mut other_peer) = pair();
        let _left = registry.register(&first, &left, || true).unwrap().unwrap();
        let _right = registry.register(&first, &right, || true).unwrap().unwrap();
        let _other = registry
            .register(&second, &other, || true)
            .unwrap()
            .unwrap();

        assert_eq!(registry.close_device(&first), 2);
        assert_eq!(registry.close_device(&first), 0);
        assert_eq!(left_peer.read(&mut [0]).unwrap(), 0);
        assert_eq!(right_peer.read(&mut [0]).unwrap(), 0);
        other.write_all(b"x").unwrap();
        let mut byte = [0];
        other_peer.read_exact(&mut byte).unwrap();
        assert_eq!(byte, *b"x");
        assert_eq!(registry.close_all(), 1);
        assert_eq!(other_peer.read(&mut byte).unwrap(), 0);
        assert_eq!(registry.close_all(), 0);
    }
}
