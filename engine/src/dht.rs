//! BEP 5 IPv4 peer lookup. The host opts in only for public torrents.
use crate::meta::{decode, Dict};
use std::{
    cmp::Reverse,
    collections::{hash_map::RandomState, BinaryHeap, HashMap, HashSet},
    hash::BuildHasher,
    io::{self, ErrorKind},
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    time::{Duration, Instant},
};

const MAX_QUERIES: usize = 48;
const MAX_NODES: usize = 256;
const MAX_PEERS: usize = 40;
const PARALLEL: usize = 4;
const QUERY_TIMEOUT: Duration = Duration::from_millis(1200);
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(8);
type Id = [u8; 20];

fn query(id: &Id, hash: &Id, transaction: &[u8; 4]) -> Vec<u8> {
    let mut packet = Vec::with_capacity(110);
    packet.extend_from_slice(b"d1:ad2:id20:");
    packet.extend_from_slice(id);
    packet.extend_from_slice(b"9:info_hash20:");
    packet.extend_from_slice(hash);
    packet.extend_from_slice(b"e1:q9:get_peers1:t4:");
    packet.extend_from_slice(transaction);
    packet.extend_from_slice(b"1:y1:qe");
    packet
}

fn compact(bytes: &[u8], allow_local: bool) -> Option<SocketAddr> {
    let &[a, b, c, d, hi, lo] = bytes else {
        return None;
    };
    let ip = Ipv4Addr::new(a, b, c, d);
    let port = u16::from_be_bytes([hi, lo]);
    if port == 0 || ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() {
        return None;
    }
    // A public node must not redirect the lookup to services on the local network.
    if !allow_local && (ip.is_loopback() || ip.is_private() || ip.is_link_local()) {
        return None;
    }
    Some(SocketAddr::from((ip, port)))
}

fn response<'a>(data: &'a [u8], transaction: &[u8; 4]) -> Option<Dict<'a>> {
    let crate::meta::Value::Dictionary(mut fields, _) = decode(data).ok()? else {
        return None;
    };
    if fields.get(b"t".as_slice())?.bytes().ok()? != transaction
        || fields.get(b"y".as_slice())?.bytes().ok()? != b"r"
    {
        return None;
    }
    let crate::meta::Value::Dictionary(reply, _) = fields.remove(b"r".as_slice())? else {
        return None;
    };
    if reply.get(b"id".as_slice())?.bytes().ok()?.len() != 20 {
        return None;
    }
    Some(reply)
}

fn distance(hash: &Id, id: &[u8]) -> Id {
    std::array::from_fn(|i| hash[i] ^ id[i])
}

/// Query bootstrap nodes and follow the closest referrals by XOR distance.
/// A timeout or an empty routing table returns the peers collected so far.
pub fn discover(
    info_hash: Id,
    node_id: Id,
    bootstrap: &[SocketAddr],
) -> io::Result<Vec<SocketAddr>> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    let deadline = Instant::now() + LOOKUP_TIMEOUT;
    let random = RandomState::new();
    let mut candidates = BinaryHeap::new();
    let mut seen = HashSet::new();
    let mut pending = HashMap::new();
    let mut peers = Vec::new();
    let mut sent = 0;
    let mut packet = [0; 4096];

    for &address in bootstrap
        .iter()
        .filter(|a| a.is_ipv4() && a.port() != 0)
        .take(PARALLEL)
    {
        if seen.insert(address) {
            candidates.push(Reverse(([0; 20], address)));
        }
    }

    while Instant::now() < deadline && peers.len() < MAX_PEERS {
        let now = Instant::now();
        pending.retain(|_, (_, expiry)| *expiry > now);
        while pending.len() < PARALLEL && sent < MAX_QUERIES {
            let Some(Reverse((_, address))) = candidates.pop() else {
                break;
            };
            let transaction = (random.hash_one(sent) as u32).to_be_bytes();
            sent += 1;
            if socket
                .send_to(&query(&node_id, &info_hash, &transaction), address)
                .is_ok()
            {
                pending.insert(address, (transaction, now + QUERY_TIMEOUT));
            }
        }
        let Some(next) = pending.values().map(|(_, expiry)| *expiry).min() else {
            break;
        };
        let wait = next.min(deadline).saturating_duration_since(Instant::now());
        if wait.is_zero() {
            continue;
        }
        socket.set_read_timeout(Some(wait))?;
        let (length, sender) = match socket.recv_from(&mut packet) {
            Ok(result) => result,
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::WouldBlock
                        | ErrorKind::TimedOut
                        | ErrorKind::Interrupted
                        | ErrorKind::ConnectionReset
                ) =>
            {
                continue
            }
            Err(e) => return Err(e),
        };
        let Some((transaction, _)) = pending.get(&sender) else {
            continue;
        };
        let Some(reply) = response(&packet[..length], transaction) else {
            continue;
        };
        pending.remove(&sender);
        let allow_local = sender.ip().is_loopback();
        if let Some(values) = reply.get(b"values".as_slice()).and_then(|v| v.list().ok()) {
            for value in values {
                let Some(peer) = value.bytes().ok().and_then(|v| compact(v, allow_local)) else {
                    continue;
                };
                if !peers.contains(&peer) {
                    peers.push(peer);
                    if peers.len() == MAX_PEERS {
                        break;
                    }
                }
            }
        }
        if let Some(nodes) = reply.get(b"nodes".as_slice()).and_then(|v| v.bytes().ok()) {
            if nodes.len() % 26 != 0 {
                continue;
            }
            for node in nodes.chunks_exact(26) {
                if seen.len() == MAX_NODES {
                    break;
                }
                let Some(address) = compact(&node[20..], allow_local) else {
                    continue;
                };
                if node[..20] != node_id && seen.insert(address) {
                    candidates.push(Reverse((distance(&info_hash, &node[..20]), address)));
                }
            }
        }
    }
    Ok(peers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    fn local() -> UdpSocket {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        socket
    }

    fn receive(socket: &UdpSocket) -> (SocketAddr, [u8; 4]) {
        let mut data = [0; 256];
        let (len, client) = socket.recv_from(&mut data).unwrap();
        let message = decode(&data[..len]).unwrap();
        let (fields, _) = message.dictionary().unwrap();
        assert_eq!(fields[b"q".as_slice()].bytes().unwrap(), b"get_peers");
        let (args, _) = fields[b"a".as_slice()].dictionary().unwrap();
        assert_eq!(args[b"id".as_slice()].bytes().unwrap(), &[1; 20]);
        assert_eq!(args[b"info_hash".as_slice()].bytes().unwrap(), &[2; 20]);
        (
            client,
            fields[b"t".as_slice()].bytes().unwrap().try_into().unwrap(),
        )
    }

    fn reply(transaction: [u8; 4], fields: &[u8]) -> Vec<u8> {
        let mut data = b"d1:rd2:id20:abcdefghijklmnopqrst".to_vec();
        data.extend_from_slice(fields);
        data.extend_from_slice(b"e1:t4:");
        data.extend_from_slice(&transaction);
        data.extend_from_slice(b"1:y1:re");
        data
    }

    #[test]
    fn follows_referrals_and_ignores_unmatched_replies() {
        let first = local();
        let second = local();
        let bootstrap = first.local_addr().unwrap();
        let port = second.local_addr().unwrap().port();
        let worker = thread::spawn(move || {
            let (client, transaction) = receive(&first);
            let mut referral = b"5:nodes26:abcdefghijklmnopqrst\x7f\0\0\x01".to_vec();
            referral.extend_from_slice(&port.to_be_bytes());
            first
                .send_to(&reply(transaction, &referral), client)
                .unwrap();
            let (client, transaction) = receive(&second);
            let fake = b"6:valuesl6:\x7f\0\0\x01\x01\x02e";
            first.send_to(&reply(transaction, fake), client).unwrap();
            let mut wrong = transaction;
            wrong[0] ^= 1;
            second.send_to(&reply(wrong, fake), client).unwrap();
            let valid = b"6:valuesl6:\x7f\0\0\x01\x1a\xe16:\x7f\0\0\x01\x1a\xe13:bade";
            second.send_to(&reply(transaction, valid), client).unwrap();
        });
        let peers = discover([2; 20], [1; 20], &[bootstrap]).unwrap();
        worker.join().unwrap();
        assert_eq!(peers, [SocketAddr::from((Ipv4Addr::LOCALHOST, 6881))]);
    }

    #[test]
    fn malformed_packets_and_invalid_endpoints_are_ignored() {
        assert!(response(b"invalid", &[0; 4]).is_none());
        assert!(response(b"d1:rd2:id1:xe1:t4:abcd1:y1:re", b"abcd").is_none());
        assert!(compact(&[127, 0, 0, 1, 1, 1], false).is_none());
        assert!(compact(&[192, 168, 1, 1, 1, 1], false).is_none());
        assert!(compact(&[8, 8, 8, 8, 0, 0], true).is_none());
        assert!(compact(&[0; 5], true).is_none());
        assert!(discover([0; 20], [1; 20], &[]).unwrap().is_empty());
    }
}
