//! IPv4 UDP tracker client (BEP 15) with URLData support (BEP 41).
use crate::tracker::compact_peers;
use std::{
    hash::{BuildHasher, RandomState},
    io::{self, ErrorKind},
    net::{SocketAddr, ToSocketAddrs, UdpSocket},
    time::{Duration, Instant},
};

const PROTOCOL_ID: u64 = 0x0000_0417_2710_1980;
const CONNECT: u32 = 0;
const ANNOUNCE: u32 = 1;
const ERROR: u32 = 3;
const TIMEOUT: Duration = Duration::from_secs(3);

fn endpoint(url: &str) -> io::Result<(&str, u16, &str)> {
    let rest = url.strip_prefix("udp://").ok_or(ErrorKind::InvalidInput)?;
    let (authority, path) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
    let (host, port) = authority.rsplit_once(':').ok_or(ErrorKind::InvalidInput)?;
    let port = port.parse::<u16>().map_err(|_| ErrorKind::InvalidInput)?;
    if host.is_empty()
        || host.len() > 253
        || !host
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
        || port == 0
        || url.contains('#')
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
        || path.len() > 8192
    {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok((host, port, path))
}

fn exchange(
    socket: &UdpSocket,
    request: &[u8],
    expected: u32,
    transaction: u32,
) -> io::Result<Vec<u8>> {
    let mut response = vec![0; 65535];
    for _ in 0..2 {
        socket.send(request)?;
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            socket.set_read_timeout(Some(remaining))?;
            let n = match socket.recv(&mut response) {
                Ok(n) => n,
                Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            // A connected UDP socket restricts the source. Ignore stale replies
            // without letting a stream of unrelated datagrams extend our deadline.
            if n < 8 || response[4..8] != transaction.to_be_bytes() {
                continue;
            }
            if response[..4] == ERROR.to_be_bytes() {
                return Err(io::Error::new(
                    ErrorKind::ConnectionRefused,
                    "UDP tracker rejected request",
                ));
            }
            if response[..4] != expected.to_be_bytes() {
                return Err(ErrorKind::InvalidData.into());
            }
            response.truncate(n);
            return Ok(response);
        }
    }
    Err(ErrorKind::TimedOut.into())
}

/// Announce once to the first IPv4 address returned by the system resolver.
/// The caller owns the schedule for subsequent announces.
pub fn announce(
    url: &str,
    info_hash: [u8; 20],
    peer_id: [u8; 20],
    port: u16,
    downloaded: u64,
    uploaded: u64,
    left: u64,
) -> io::Result<Vec<SocketAddr>> {
    let (host, tracker_port, path) = endpoint(url)?;
    let address = (host, tracker_port)
        .to_socket_addrs()?
        .find(SocketAddr::is_ipv4)
        .ok_or(ErrorKind::AddrNotAvailable)?;
    let socket = UdpSocket::bind("0.0.0.0:0")?;
    socket.connect(address)?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    let random = RandomState::new();
    let tx = random.hash_one(0u8) as u32;
    let mut connect = [0; 16];
    connect[..8].copy_from_slice(&PROTOCOL_ID.to_be_bytes());
    connect[8..12].copy_from_slice(&CONNECT.to_be_bytes());
    connect[12..].copy_from_slice(&tx.to_be_bytes());
    let response = exchange(&socket, &connect, CONNECT, tx)?;
    if response.len() < 16 {
        return Err(ErrorKind::InvalidData.into());
    }

    let tx = random.hash_one(1u8) as u32;
    let mut request = Vec::with_capacity(98 + path.len());
    request.extend_from_slice(&response[8..16]);
    request.extend_from_slice(&ANNOUNCE.to_be_bytes());
    request.extend_from_slice(&tx.to_be_bytes());
    request.extend_from_slice(&info_hash);
    request.extend_from_slice(&peer_id);
    request.extend_from_slice(&downloaded.to_be_bytes());
    request.extend_from_slice(&left.to_be_bytes());
    request.extend_from_slice(&uploaded.to_be_bytes());
    request.extend_from_slice(&0u32.to_be_bytes()); // event: none
    request.extend_from_slice(&0u32.to_be_bytes()); // tracker observes source IP
    request.extend_from_slice(&peer_id[16..20]); // stable key for this peer
    request.extend_from_slice(&40i32.to_be_bytes());
    request.extend_from_slice(&port.to_be_bytes());
    for part in path.as_bytes().chunks(255) {
        request.extend_from_slice(&[2, part.len() as u8]);
        request.extend_from_slice(part);
    }
    let response = exchange(&socket, &request, ANNOUNCE, tx)?;
    if response.len() < 20 {
        return Err(ErrorKind::InvalidData.into());
    }
    compact_peers(&response[20..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    fn mock(handler: impl FnOnce(UdpSocket) + Send + 'static) -> (String, thread::JoinHandle<()>) {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let url = format!("udp://localhost:{}", socket.local_addr().unwrap().port());
        (url, thread::spawn(move || handler(socket)))
    }

    fn query(url: &str) -> io::Result<Vec<SocketAddr>> {
        announce(url, [1; 20], [2; 20], 6881, 7, 9, 11)
    }

    #[test]
    fn sends_connect_and_announce_with_url_data() {
        let (url, server) = mock(|socket| {
            let mut packet = [0; 1024];
            let (n, client) = socket.recv_from(&mut packet).unwrap();
            assert_eq!(n, 16);
            assert_eq!(packet[..8], PROTOCOL_ID.to_be_bytes());
            assert_eq!(packet[8..12], CONNECT.to_be_bytes());
            let mut response = [0; 16];
            response[4..8].copy_from_slice(&packet[12..16]);
            response[8..].copy_from_slice(&42u64.to_be_bytes());
            let mut stale = response;
            stale[4] ^= 1;
            socket.send_to(&stale, client).unwrap();
            socket.send_to(&response, client).unwrap();
            let (n, source) = socket.recv_from(&mut packet).unwrap();
            assert_eq!(source, client);
            assert_eq!(packet[..8], 42u64.to_be_bytes());
            assert_eq!(packet[8..12], ANNOUNCE.to_be_bytes());
            assert_eq!(packet[16..36], [1; 20]);
            assert_eq!(packet[36..56], [2; 20]);
            assert_eq!(packet[56..64], 7u64.to_be_bytes());
            assert_eq!(packet[64..72], 11u64.to_be_bytes());
            assert_eq!(packet[72..80], 9u64.to_be_bytes());
            assert_eq!(packet[96..98], 6881u16.to_be_bytes());
            assert_eq!(&packet[98..n], b"\x02\x0f/announce?key=a");
            let mut reply = vec![0; 20];
            reply[..8].copy_from_slice(&packet[8..16]);
            reply.extend_from_slice(&[127, 0, 0, 1, 0x1a, 0xe1]);
            socket.send_to(&reply, client).unwrap();
        });
        let peers = query(&format!("{url}/announce?key=a")).unwrap();
        server.join().unwrap();
        assert_eq!(peers, ["127.0.0.1:6881".parse::<SocketAddr>().unwrap()]);
    }

    #[test]
    fn rejects_tracker_errors_and_truncated_connections() {
        for (action, kind) in [
            (ERROR, ErrorKind::ConnectionRefused),
            (CONNECT, ErrorKind::InvalidData),
        ] {
            let (url, server) = mock(move |socket| {
                let mut packet = [0; 16];
                let (_, client) = socket.recv_from(&mut packet).unwrap();
                let mut reply = [0; 8];
                reply[..4].copy_from_slice(&action.to_be_bytes());
                reply[4..].copy_from_slice(&packet[12..16]);
                socket.send_to(&reply, client).unwrap();
            });
            assert_eq!(query(&url).unwrap_err().kind(), kind);
            server.join().unwrap();
        }
    }

    #[test]
    fn rejects_invalid_authorities() {
        for url in [
            "http://localhost:80",
            "udp://host",
            "udp://:1",
            "udp://x:0",
            "udp://x:1#y",
            "udp://a@b:2",
        ] {
            assert!(endpoint(url).is_err());
        }
    }
}
