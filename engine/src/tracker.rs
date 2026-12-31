use crate::meta::Meta;
use std::{
    fmt::Write,
    io,
    net::{Ipv4Addr, SocketAddr},
};

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Announce {
    pub downloaded: u64,
    pub uploaded: u64,
    pub left: u64,
    pub port: u16,
}

/// The host supplies the HTTP transport, including TLS and redirect policy.
pub fn announce(meta: &Meta, tracker: &str, peer_id: &[u8; 20], stats: Announce) -> Option<String> {
    if !(tracker.starts_with("http://") || tracker.starts_with("https://")) || tracker.contains('#')
    {
        return None;
    }
    let mut url = tracker.to_owned();
    url.push(if url.contains('?') { '&' } else { '?' });
    url.push_str("info_hash=");
    for byte in meta.info_hash {
        write!(url, "%{byte:02X}").unwrap();
    }
    url.push_str("&peer_id=");
    for byte in peer_id {
        write!(url, "%{byte:02X}").unwrap();
    }
    write!(
        url,
        "&port={}&uploaded={}&downloaded={}&left={}&compact=1&numwant=40",
        stats.port, stats.uploaded, stats.downloaded, stats.left
    )
    .unwrap();
    Some(url)
}

pub(crate) fn compact_peers(bytes: &[u8]) -> io::Result<Vec<SocketAddr>> {
    if bytes.len() % 6 != 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut peers = Vec::new();
    for entry in bytes.chunks_exact(6) {
        let ip = Ipv4Addr::new(entry[0], entry[1], entry[2], entry[3]);
        let port = u16::from_be_bytes([entry[4], entry[5]]);
        if port != 0 && !ip.is_unspecified() && !ip.is_multicast() && !ip.is_broadcast() {
            let address = SocketAddr::from((ip, port));
            if !peers.contains(&address) {
                peers.push(address);
            }
            if peers.len() == 40 {
                break;
            }
        }
    }
    Ok(peers)
}

pub fn peers(response: &[u8]) -> io::Result<Vec<SocketAddr>> {
    if response.len() > 1024 * 1024 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let root = crate::meta::decode(response)?;
    let (fields, _) = root.dictionary()?;
    if fields.contains_key(b"failure reason".as_slice()) {
        return Err(io::ErrorKind::ConnectionRefused.into());
    }
    let peers = fields
        .get(b"peers".as_slice())
        .ok_or(io::ErrorKind::InvalidData)?;
    compact_peers(peers.bytes()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_response() {
        let data = b"d8:intervali60e5:peers12:\x7f\0\0\x01\x1a\xe1\x7f\0\0\x01\x1a\xe1e";
        assert_eq!(
            peers(data).unwrap(),
            ["127.0.0.1:6881".parse::<SocketAddr>().unwrap()]
        );
        assert!(peers(b"d5:peers1:xe").is_err());
        assert!(peers(b"d14:failure reason3:whye").is_err());
    }

    #[test]
    fn preserves_query_and_encodes_binary_fields() {
        let meta = Meta {
            name: "x".into(),
            info_hash: [0xff; 20],
            piece_length: 1,
            pieces: vec![],
            files: vec![],
            total: 9,
            trackers: vec![],
            private: false,
        };
        let url = announce(
            &meta,
            "https://example.org/a?key=1",
            &[0; 20],
            Announce {
                port: 6881,
                uploaded: 10,
                downloaded: 2,
                left: 9,
            },
        )
        .unwrap();
        assert!(url.starts_with("https://example.org/a?key=1&info_hash=%FF%FF"));
        assert!(url.contains("&peer_id=%00%00"));
        assert!(url.contains("&left=9&compact=1"));
    }
}
