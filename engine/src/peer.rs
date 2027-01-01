//! BitTorrent v1 TCP wire protocol for a single remote peer.
use crate::{meta::Meta, sha1};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

const PROTOCOL: &[u8] = b"\x13BitTorrent protocol";
const BLOCK: usize = 16 * 1024;
const WINDOW: usize = 8;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const PIECE_TIMEOUT: Duration = Duration::from_secs(60);

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message)
}

fn read_exact(stream: &mut TcpStream, mut buf: &mut [u8], deadline: Instant) -> io::Result<()> {
    // A peer can keep a per-read timeout alive by trickling bytes.
    while !buf.is_empty() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                ErrorKind::TimedOut,
                "peer deadline exceeded",
            ));
        }
        stream.set_read_timeout(Some(remaining.min(IO_TIMEOUT)))?;
        match stream.read(buf) {
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(n) => buf = &mut buf[n..],
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::WouldBlock => return Err(ErrorKind::TimedOut.into()),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn number(bytes: &[u8]) -> u32 {
    u32::from_be_bytes(bytes.try_into().expect("four-byte wire field"))
}

pub struct Peer {
    stream: TcpStream,
    hashes: Vec<[u8; 20]>,
    piece_length: u32,
    total: u64,
    available: Vec<u8>,
    received_bitfield: bool,
    choked: bool,
}

impl Peer {
    pub fn connect(addr: SocketAddr, meta: &Meta, peer_id: [u8; 20]) -> io::Result<Self> {
        let mut stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)?;
        stream.set_write_timeout(Some(IO_TIMEOUT))?;
        let mut handshake = [0; 68];
        handshake[..20].copy_from_slice(PROTOCOL);
        handshake[28..48].copy_from_slice(&meta.info_hash);
        handshake[48..].copy_from_slice(&peer_id);
        stream.write_all(&handshake)?;
        read_exact(
            &mut stream,
            &mut handshake,
            Instant::now() + CONNECT_TIMEOUT,
        )?;
        if &handshake[..20] != PROTOCOL || handshake[28..48] != meta.info_hash {
            return Err(invalid("peer handshake does not match torrent"));
        }
        if handshake[48..] == peer_id {
            return Err(invalid("connection to self"));
        }
        stream.write_all(&[0, 0, 0, 1, 2])?; // interested
        Ok(Self {
            stream,
            hashes: meta.pieces.clone(),
            piece_length: meta.piece_length,
            total: meta.total,
            available: vec![0; meta.pieces.len().div_ceil(8)],
            received_bitfield: false,
            choked: true,
        })
    }

    fn request(&mut self, index: usize, offset: usize, length: usize) -> io::Result<()> {
        let mut message = [0; 17];
        message[..5].copy_from_slice(&[0, 0, 0, 13, 6]);
        message[5..9].copy_from_slice(&(index as u32).to_be_bytes());
        message[9..13].copy_from_slice(&(offset as u32).to_be_bytes());
        message[13..].copy_from_slice(&(length as u32).to_be_bytes());
        self.stream.write_all(&message)
    }

    fn read_message(&mut self, deadline: Instant, message: &mut Vec<u8>) -> io::Result<()> {
        let mut header = [0; 4];
        read_exact(&mut self.stream, &mut header, deadline)?;
        let size = number(&header) as usize;
        if size > (BLOCK + 9).max(self.available.len() + 1) {
            return Err(invalid("oversized peer message"));
        }
        message.resize(size, 0);
        read_exact(&mut self.stream, message, deadline)
    }

    fn has_pending_messages(&self) -> io::Result<bool> {
        // A previously missing piece may have been announced since the last call.
        self.stream.set_nonblocking(true)?;
        let result = self.stream.peek(&mut [0]);
        self.stream.set_nonblocking(false)?;
        match result {
            Ok(0) => Err(ErrorKind::UnexpectedEof.into()),
            Ok(_) => Ok(true),
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn bitfield(&mut self, bits: &[u8]) -> io::Result<()> {
        if self.received_bitfield || bits.len() != self.available.len() {
            return Err(invalid("unexpected bitfield"));
        }
        let spare = (8 - self.hashes.len() % 8) % 8;
        if spare != 0 && bits.last().unwrap() & ((1 << spare) - 1) != 0 {
            return Err(invalid("nonzero spare bits"));
        }
        self.available.copy_from_slice(bits);
        self.received_bitfield = true;
        Ok(())
    }

    // A TCP handshake alone does not mean the peer is willing to send data.
    pub(crate) fn wait_ready(&mut self, index: usize) -> io::Result<()> {
        if index >= self.hashes.len() {
            return Err(ErrorKind::InvalidInput.into());
        }
        let deadline = Instant::now() + IO_TIMEOUT;
        let mut message = Vec::new();
        loop {
            let available = self.available[index / 8] & (0x80 >> (index % 8)) != 0;
            if available && !self.choked {
                return Ok(());
            }
            if !available
                && (self.received_bitfield || !self.choked)
                && !self.has_pending_messages()?
            {
                return Err(ErrorKind::NotFound.into());
            }
            self.read_message(deadline, &mut message)?;
            if !self.control(&message)? {
                return Err(invalid("unexpected piece before request"));
            }
        }
    }

    fn control(&mut self, message: &[u8]) -> io::Result<bool> {
        match message {
            [] | [2] | [3] => {}
            [0] => self.choked = true,
            [1] => self.choked = false,
            [4, piece @ ..] if piece.len() == 4 => {
                let id = number(piece) as usize;
                if id >= self.hashes.len() {
                    return Err(invalid("invalid have index"));
                }
                self.available[id / 8] |= 0x80 >> (id % 8);
            }
            [5, bits @ ..] => self.bitfield(bits)?,
            // Some clients send an extension handshake even with no extensions negotiated.
            [20, 0, ..] => {}
            [7, ..] => return Ok(false),
            _ => return Err(invalid("unexpected peer message")),
        }
        Ok(true)
    }

    /// Download and verify one piece. Reconnect after errors other than NotFound.
    pub fn download(&mut self, index: usize) -> io::Result<Vec<u8>> {
        let hash = *self.hashes.get(index).ok_or(ErrorKind::InvalidInput)?;
        let index_u32 = u32::try_from(index).map_err(|_| ErrorKind::InvalidInput)?;
        let start = u64::from(index_u32) * u64::from(self.piece_length);
        let size = self
            .total
            .saturating_sub(start)
            .min(self.piece_length.into()) as usize;
        if size == 0 || size > 64 * 1024 * 1024 {
            return Err(ErrorKind::InvalidInput.into());
        }

        let deadline = Instant::now() + PIECE_TIMEOUT;
        let mut message = Vec::new();
        let mut data = Vec::new();
        let mut received = vec![false; size.div_ceil(BLOCK)];
        let mut requested = 0;
        let mut pending = 0;
        let mut completed = 0;
        while completed < received.len() {
            if self.available[index / 8] & (0x80 >> (index % 8)) == 0 {
                if (self.received_bitfield || !self.choked) && !self.has_pending_messages()? {
                    return Err(ErrorKind::NotFound.into());
                }
            } else if !self.choked {
                if data.is_empty() {
                    data.resize(size, 0);
                }
                while requested < received.len() && pending < WINDOW {
                    let offset = requested * BLOCK;
                    self.request(index, offset, (size - offset).min(BLOCK))?;
                    requested += 1;
                    pending += 1;
                }
            }

            self.read_message(deadline, &mut message)?;
            if message == [0] && pending != 0 {
                return Err(io::Error::new(
                    ErrorKind::ConnectionAborted,
                    "choked during download",
                ));
            }
            if self.control(&message)? {
                continue;
            }
            match message.as_slice() {
                [7, payload @ ..] if payload.len() >= 8 => {
                    let offset = number(&payload[4..8]) as usize;
                    let block = offset / BLOCK;
                    let bytes = &payload[8..];
                    if number(&payload[..4]) as usize != index
                        || offset % BLOCK != 0
                        || block >= requested
                        || received[block]
                        || bytes.len() != (size - offset).min(BLOCK)
                    {
                        return Err(invalid("unexpected piece block"));
                    }
                    data[offset..offset + bytes.len()].copy_from_slice(bytes);
                    received[block] = true;
                    completed += 1;
                    pending -= 1;
                }
                _ => return Err(invalid("unexpected peer message")),
            }
        }
        if sha1::digest(&data) != hash {
            return Err(invalid("piece hash mismatch"));
        }
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    fn meta(data: &[u8]) -> Meta {
        Meta {
            name: "sample".into(),
            info_hash: [1; 20],
            piece_length: (BLOCK * 10) as u32,
            pieces: data.chunks(BLOCK * 10).map(sha1::digest).collect(),
            files: vec![],
            total: data.len() as u64,
            trackers: vec![],
            private: false,
        }
    }

    fn connect(
        meta: &Meta,
        serve: impl FnOnce(TcpStream) + Send + 'static,
    ) -> (Peer, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hash = meta.info_hash;
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut hello = [0; 68];
            stream.read_exact(&mut hello).unwrap();
            assert_eq!(&hello[..20], PROTOCOL);
            assert_eq!(&hello[28..48], &hash);
            assert_eq!(&hello[48..], &[2; 20]);
            hello[48..].fill(3);
            stream.write_all(&hello).unwrap();
            let mut interested = [0; 5];
            stream.read_exact(&mut interested).unwrap();
            assert_eq!(interested, [0, 0, 0, 1, 2]);
            serve(stream);
        });
        (Peer::connect(addr, meta, [2; 20]).unwrap(), server)
    }

    fn request(stream: &mut TcpStream) -> (usize, usize, usize) {
        let mut buf = [0; 17];
        stream.read_exact(&mut buf).unwrap();
        assert_eq!(buf[..5], [0, 0, 0, 13, 6]);
        (
            number(&buf[5..9]) as usize,
            number(&buf[9..13]) as usize,
            number(&buf[13..]) as usize,
        )
    }

    fn reply(stream: &mut TcpStream, index: usize, offset: usize, bytes: &[u8]) {
        stream
            .write_all(&((bytes.len() + 9) as u32).to_be_bytes())
            .unwrap();
        stream.write_all(&[7]).unwrap();
        stream.write_all(&(index as u32).to_be_bytes()).unwrap();
        stream.write_all(&(offset as u32).to_be_bytes()).unwrap();
        stream.write_all(bytes).unwrap();
    }

    #[test]
    fn downloads_out_of_order_and_short_final_piece() {
        let data: Vec<u8> = (0..BLOCK * 10 + 5).map(|i| (i / BLOCK) as u8).collect();
        let meta = meta(&data);
        let expected = data.clone();
        let (mut peer, server) = connect(&meta, move |mut stream| {
            stream
                .write_all(&[0, 0, 0, 2, 5, 0xc0, 0, 0, 0, 0, 0, 0, 0, 1, 1])
                .unwrap();
            for n in 0..WINDOW {
                assert_eq!(request(&mut stream), (0, n * BLOCK, BLOCK));
            }
            for n in (0..WINDOW).rev() {
                reply(&mut stream, 0, n * BLOCK, &data[n * BLOCK..(n + 1) * BLOCK]);
            }
            for n in WINDOW..10 {
                assert_eq!(request(&mut stream), (0, n * BLOCK, BLOCK));
                reply(&mut stream, 0, n * BLOCK, &data[n * BLOCK..(n + 1) * BLOCK]);
            }
            assert_eq!(request(&mut stream), (1, 0, 5));
            reply(&mut stream, 1, 0, &data[BLOCK * 10..]);
        });
        assert_eq!(peer.download(0).unwrap(), expected[..BLOCK * 10]);
        assert_eq!(peer.download(1).unwrap(), expected[BLOCK * 10..]);
        server.join().unwrap();
    }

    #[test]
    fn learns_about_piece_from_have_after_missing_bitfield_entry() {
        let (tx, rx) = std::sync::mpsc::channel();
        let (mut peer, server) = connect(&meta(b"ok"), move |mut stream| {
            stream.write_all(&[0, 0, 0, 2, 5, 0]).unwrap();
            rx.recv().unwrap();
            stream
                .write_all(&[0, 0, 0, 5, 4, 0, 0, 0, 0, 0, 0, 0, 1, 1])
                .unwrap();
            assert_eq!(request(&mut stream), (0, 0, 2));
            reply(&mut stream, 0, 0, b"ok");
        });
        assert_eq!(peer.download(0).unwrap_err().kind(), ErrorKind::NotFound);
        tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        while !peer.has_pending_messages().unwrap() {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        assert_eq!(peer.download(0).unwrap(), b"ok");
        server.join().unwrap();
    }

    #[test]
    fn rejects_invalid_messages_before_allocating() {
        for message in [
            &[255, 255, 255, 255][..],
            &[0, 0, 0, 2, 5, 0x81],
            &[0, 0, 0, 5, 4, 0, 0, 0, 1],
            &[0, 0, 0, 9, 7, 0, 0, 0, 0, 0, 0, 0, 0],
        ] {
            let (mut peer, server) = connect(&meta(b"ok"), move |mut stream| {
                stream.write_all(message).unwrap();
            });
            assert_eq!(peer.download(0).unwrap_err().kind(), ErrorKind::InvalidData);
            server.join().unwrap();
        }
    }

    #[test]
    fn rejects_corrupt_piece_and_wrong_offset() {
        for offset in [0, u32::MAX as usize] {
            let (mut peer, server) = connect(&meta(b"ok"), move |mut stream| {
                stream
                    .write_all(&[0, 0, 0, 2, 5, 0x80, 0, 0, 0, 1, 1])
                    .unwrap();
                assert_eq!(request(&mut stream), (0, 0, 2));
                reply(&mut stream, 0, offset, b"no");
            });
            assert_eq!(peer.download(0).unwrap_err().kind(), ErrorKind::InvalidData);
            server.join().unwrap();
        }
    }
}
