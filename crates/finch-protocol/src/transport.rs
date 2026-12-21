//! Shared QUIC socket setup for bursts of keyframe and delta traffic.
use std::net::{SocketAddr, UdpSocket};

const RECEIVE_BUFFER: usize = 2 * 1024 * 1024;

/// Quinn's datagram buffer only sees packets after the OS queue. A 1 MiB
/// keyframe can fill a default 64 KiB Windows queue while the task is asleep.
/// Respect larger defaults and allow platforms that cap socket buffers.
pub fn bind_media(addr: SocketAddr) -> std::io::Result<UdpSocket> {
    let udp = UdpSocket::bind(addr)?;
    let socket = socket2::SockRef::from(&udp);
    if socket.recv_buffer_size().is_ok_and(|n| n < RECEIVE_BUFFER) {
        let _ = socket.set_recv_buffer_size(RECEIVE_BUFFER);
    }
    Ok(udp)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn windows_media_socket_can_buffer_a_keyframe_burst() {
        let udp = bind_media(([127, 0, 0, 1], 0).into()).unwrap();
        assert!(socket2::SockRef::from(&udp).recv_buffer_size().unwrap() >= 1024 * 1024);
    }
}