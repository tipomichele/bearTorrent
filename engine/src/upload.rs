//! Incoming BitTorrent v1 connections. Each torrent has its own listener and
//! one bandwidth budget shared by all of its connected peers.
use crate::{meta::Meta, storage::Storage};
use std::{
    io::{self, ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Condvar, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const PROTOCOL: &[u8] = b"\x13BitTorrent protocol";
const MAX_BLOCK: usize = 16 * 1024;
const MAX_PEERS: usize = 8;
const POLL: Duration = Duration::from_millis(100);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const IDLE_TIMEOUT: Duration = Duration::from_secs(180);

pub struct Seeder {
    port: u16,
    shared: Arc<Shared>,
    listener: Option<JoinHandle<()>>,
}

struct Shared {
    info_hash: [u8; 20],
    peer_id: [u8; 20],
    bitfield: Vec<u8>,
    storage: Storage,
    stopped: AtomicBool,
    uploaded: AtomicU64,
    peers: AtomicUsize,
    budget: Mutex<Budget>,
    wake: Condvar,
}

struct Budget {
    limit: u64,
    // Keep fractional bytes so that a low limit still makes progress.
    credit: f64,
    updated: Instant,
}

impl Budget {
    fn new(limit: u64) -> Self {
        Self {
            limit,
            credit: 0.0,
            updated: Instant::now(),
        }
    }

    fn take(&mut self, wanted: usize) -> usize {
        if self.limit == 0 {
            return wanted;
        }
        let elapsed = self.updated.elapsed().as_secs_f64();
        self.updated = Instant::now();
        let rate = self.limit as f64;
        // Bound bursts after idle periods to 100 ms of payload.
        self.credit = (self.credit + elapsed * rate).min((rate / 10.0).max(1.0));
        // Batch writes into roughly 10 ms of data instead of sending a
        // separate TCP packet for every newly accrued byte.
        let batch = wanted.min(((rate / 100.0) as usize).max(1));
        if self.credit < batch as f64 {
            return 0;
        }
        let granted = wanted.min(self.credit as usize);
        self.credit -= granted as f64;
        granted
    }
}

impl Seeder {
    pub fn start(
        meta: &Meta,
        root: &Path,
        selected: &[usize],
        peer_id: [u8; 20],
        limit_bps: u64,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind("0.0.0.0:0")?;
        Self::start_on(listener, meta, root, selected, peer_id, limit_bps)
    }

    /// Reuse the port already announced by the downloader.
    pub fn start_on(
        listener: TcpListener,
        meta: &Meta,
        root: &Path,
        selected: &[usize],
        peer_id: [u8; 20],
        limit_bps: u64,
    ) -> io::Result<Self> {
        let (storage, bitfield) = Self::prepare(meta, root, selected)?;
        for index in 0..meta.pieces.len() {
            if bitfield[index / 8] & (0x80 >> (index % 8)) != 0 {
                storage.read(index)?;
            }
        }
        Self::listen(
            listener,
            meta.info_hash,
            storage,
            bitfield,
            peer_id,
            limit_bps,
        )
    }

    /// The downloader has just checked every selected piece. Avoid a second
    /// full disk scan; every piece is still validated before serving it.
    pub(crate) fn start_verified(
        listener: TcpListener,
        meta: &Meta,
        root: &Path,
        selected: &[usize],
        peer_id: [u8; 20],
        limit_bps: u64,
    ) -> io::Result<Self> {
        let (storage, bitfield) = Self::prepare(meta, root, selected)?;
        Self::listen(
            listener,
            meta.info_hash,
            storage,
            bitfield,
            peer_id,
            limit_bps,
        )
    }

    fn prepare(meta: &Meta, root: &Path, selected: &[usize]) -> io::Result<(Storage, Vec<u8>)> {
        if !(1..=16 * 1024 * 1024).contains(&meta.piece_length) {
            return Err(ErrorKind::InvalidInput.into());
        }
        let storage = Storage::open(root, meta, selected)?;
        let mut bitfield = vec![0u8; meta.pieces.len().div_ceil(8)];
        let length = u64::from(meta.piece_length);
        let mut offset = 0;
        let mut wanted = vec![false; meta.files.len()];
        for &index in selected {
            wanted[index] = true;
        }
        for (file, included) in meta.files.iter().zip(wanted) {
            let end = offset + file.length;
            if included && file.length > 0 {
                for piece in offset / length..end.div_ceil(length) {
                    let index = piece as usize;
                    bitfield[index / 8] |= 0x80 >> (index % 8);
                }
            }
            offset = end;
        }
        if bitfield.iter().all(|&b| b == 0) {
            return Err(ErrorKind::InvalidInput.into());
        }
        Ok((storage, bitfield))
    }

    fn listen(
        listener: TcpListener,
        info_hash: [u8; 20],
        storage: Storage,
        bitfield: Vec<u8>,
        peer_id: [u8; 20],
        limit_bps: u64,
    ) -> io::Result<Self> {
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let shared = Arc::new(Shared {
            info_hash,
            peer_id,
            bitfield,
            storage,
            stopped: AtomicBool::new(false),
            uploaded: AtomicU64::new(0),
            peers: AtomicUsize::new(0),
            budget: Mutex::new(Budget::new(limit_bps)),
            wake: Condvar::new(),
        });
        let state = Arc::clone(&shared);
        let listener = thread::Builder::new()
            .name("bear-listener".into())
            .spawn(move || state.accept(listener))?;
        Ok(Self {
            port,
            shared,
            listener: Some(listener),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn set_limit(&self, bps: u64) {
        let mut budget = self.shared.budget.lock().unwrap();
        if budget.limit != bps {
            *budget = Budget::new(bps);
            self.shared.wake.notify_all();
        }
    }

    pub fn uploaded(&self) -> u64 {
        self.shared.uploaded.load(Ordering::Relaxed)
    }

    pub fn peers(&self) -> usize {
        self.shared.peers.load(Ordering::Relaxed)
    }
}

impl Drop for Seeder {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Release);
        self.shared.wake.notify_all();
        if let Some(listener) = self.listener.take() {
            let _ = listener.join();
        }
    }
}

impl Shared {
    fn running(&self) -> bool {
        !self.stopped.load(Ordering::Acquire)
    }

    fn accept(self: Arc<Self>, listener: TcpListener) {
        let mut workers: Vec<JoinHandle<()>> = Vec::new();
        while self.running() {
            workers.retain(|worker| !worker.is_finished());
            match listener.accept() {
                Ok((stream, _)) if workers.len() < MAX_PEERS => {
                    let shared = Arc::clone(&self);
                    if let Ok(worker) =
                        thread::Builder::new()
                            .name("bear-upload".into())
                            .spawn(move || {
                                let _ = shared.serve(stream);
                            })
                    {
                        workers.push(worker);
                    }
                }
                Ok(_) => {}
                Err(_) => thread::sleep(POLL),
            }
        }
        for worker in workers {
            let _ = worker.join();
        }
    }

    fn read(
        &self,
        stream: &mut TcpStream,
        mut buf: &mut [u8],
        timeout: Duration,
    ) -> io::Result<()> {
        let started = Instant::now();
        while !buf.is_empty() {
            if !self.running() || started.elapsed() >= timeout {
                return Err(ErrorKind::TimedOut.into());
            }
            match stream.read(buf) {
                Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(count) => buf = &mut buf[count..],
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn allowance(&self, wanted: usize) -> io::Result<usize> {
        let mut budget = self.budget.lock().unwrap();
        while self.running() {
            let count = budget.take(wanted);
            if count > 0 {
                return Ok(count);
            }
            // Wake immediately on a limit change or stop. For low rates, wait
            // until a byte is available instead of polling continuously.
            let delay = Duration::from_secs_f64((1.0 / budget.limit as f64).max(0.01)).min(POLL);
            budget = self.wake.wait_timeout(budget, delay).unwrap().0;
        }
        Err(ErrorKind::Interrupted.into())
    }

    fn send(&self, stream: &mut TcpStream, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            let count = self.allowance(bytes.len())?;
            let sent = stream.write(&bytes[..count])?;
            if sent == 0 {
                return Err(ErrorKind::WriteZero.into());
            }
            self.uploaded.fetch_add(sent as u64, Ordering::Relaxed);
            bytes = &bytes[sent..];
        }
        Ok(())
    }

    fn serve(&self, mut stream: TcpStream) -> io::Result<()> {
        stream.set_read_timeout(Some(POLL))?;
        stream.set_write_timeout(Some(POLL))?;
        stream.set_nodelay(true)?;
        let mut handshake = [0; 68];
        self.read(&mut stream, &mut handshake, HANDSHAKE_TIMEOUT)?;
        if &handshake[..20] != PROTOCOL
            || handshake[28..48] != self.info_hash
            || handshake[48..] == self.peer_id
        {
            return Err(ErrorKind::InvalidData.into());
        }
        handshake[20..28].fill(0);
        handshake[48..].copy_from_slice(&self.peer_id);
        stream.write_all(&handshake)?;
        stream.write_all(&((self.bitfield.len() + 1) as u32).to_be_bytes())?;
        stream.write_all(&[5])?;
        stream.write_all(&self.bitfield)?;
        self.peers.fetch_add(1, Ordering::Relaxed);
        let result = self.requests(&mut stream);
        self.peers.fetch_sub(1, Ordering::Relaxed);
        result
    }

    fn requests(&self, stream: &mut TcpStream) -> io::Result<()> {
        let mut interested = false;
        let mut message = Vec::new();
        // Reuse the verified bytes for consecutive requests for the same
        // piece. The snapshot stays valid even if the file changes on disk.
        let mut cached = None;
        while self.running() {
            let mut header = [0; 4];
            self.read(stream, &mut header, IDLE_TIMEOUT)?;
            let len = u32::from_be_bytes(header) as usize;
            if len > (self.bitfield.len() + 1).max(13) {
                return Err(ErrorKind::InvalidData.into());
            }
            message.resize(len, 0);
            self.read(stream, &mut message, HANDSHAKE_TIMEOUT)?;
            match message.as_slice() {
                [] | [0] | [1] | [4, _, _, _, _] => {}
                [5, bits @ ..] if bits.len() == self.bitfield.len() => {}
                [2] => {
                    interested = true;
                    stream.write_all(&[0, 0, 0, 1, 1])?;
                }
                [3] => {
                    interested = false;
                    stream.write_all(&[0, 0, 0, 1, 0])?;
                }
                // Requests are processed serially. A cancel can only refer to
                // a block that has already been sent.
                [8, ..] if len == 13 => {}
                [6, ..] if len == 13 && interested => {
                    self.block(stream, &message[1..], &mut cached)?
                }
                _ => return Err(ErrorKind::InvalidData.into()),
            }
        }
        Ok(())
    }

    fn block(
        &self,
        stream: &mut TcpStream,
        request: &[u8],
        cached: &mut Option<(usize, Vec<u8>)>,
    ) -> io::Result<()> {
        let index = u32::from_be_bytes(request[..4].try_into().unwrap()) as usize;
        let offset = u32::from_be_bytes(request[4..8].try_into().unwrap()) as usize;
        let length = u32::from_be_bytes(request[8..].try_into().unwrap()) as usize;
        if !(1..=MAX_BLOCK).contains(&length)
            || self
                .bitfield
                .get(index / 8)
                .is_none_or(|bits| bits & (0x80 >> (index % 8)) == 0)
        {
            return Err(ErrorKind::InvalidData.into());
        }
        // Never serve a piece that has changed since the initial check.
        if cached.as_ref().is_none_or(|(piece, _)| *piece != index) {
            *cached = Some((index, self.storage.read(index)?));
        }
        let data = &cached.as_ref().unwrap().1;
        let end = offset.checked_add(length).ok_or(ErrorKind::InvalidData)?;
        let block = data.get(offset..end).ok_or(ErrorKind::InvalidData)?;
        let mut header = [0; 13];
        header[..4].copy_from_slice(&((length + 9) as u32).to_be_bytes());
        header[4] = 7;
        header[5..].copy_from_slice(&request[..8]);
        stream.write_all(&header)?;
        self.send(stream, block)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{meta::File, peer::Peer, sha1};
    use std::{fs, path::PathBuf};

    struct Fixture {
        root: PathBuf,
        meta: Meta,
        data: Vec<u8>,
    }

    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "bear-upload-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            let data = vec![42; MAX_BLOCK * 2 + 3];
            fs::write(root.join("first"), &data[..MAX_BLOCK * 2]).unwrap();
            fs::write(root.join("last"), &data[MAX_BLOCK * 2..]).unwrap();
            let meta = Meta {
                name: "fixture".into(),
                info_hash: [1; 20],
                piece_length: (MAX_BLOCK * 2) as u32,
                total: data.len() as u64,
                pieces: data.chunks(MAX_BLOCK * 2).map(sha1::digest).collect(),
                files: vec![
                    File {
                        path: "first".into(),
                        length: (MAX_BLOCK * 2) as u64,
                        padding: false,
                    },
                    File {
                        path: "last".into(),
                        length: 3,
                        padding: false,
                    },
                ],
                trackers: vec![],
                private: false,
            };
            Self { root, meta, data }
        }

        fn peer(&self, port: u16) -> Peer {
            Peer::connect(([127, 0, 0, 1], port).into(), &self.meta, [3; 20]).unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.root).unwrap();
        }
    }

    #[test]
    fn verifies_and_serves_only_selected_pieces() {
        let fixture = Fixture::new();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seeder =
            Seeder::start_on(listener, &fixture.meta, &fixture.root, &[0], [2; 20], 0).unwrap();
        assert_eq!(seeder.port(), port);
        let mut peer = fixture.peer(port);
        assert_eq!(peer.download(0).unwrap(), fixture.data[..MAX_BLOCK * 2]);
        assert_eq!(peer.download(1).unwrap_err().kind(), ErrorKind::NotFound);
        assert_eq!(seeder.peers(), 1);
        assert_eq!(seeder.uploaded(), (MAX_BLOCK * 2) as u64);
        drop(peer);
        fs::write(fixture.root.join("first"), vec![1; MAX_BLOCK * 2]).unwrap();
        assert!(fixture.peer(port).download(0).is_err());
        assert_eq!(seeder.uploaded(), (MAX_BLOCK * 2) as u64);
        assert!(Seeder::start(&fixture.meta, &fixture.root, &[0], [2; 20], 0).is_err());
    }

    #[test]
    fn shares_limit_and_changes_it_while_connected() {
        let fixture = Fixture::new();
        let rate = (MAX_BLOCK * 4) as u64;
        let seeder = Seeder::start(&fixture.meta, &fixture.root, &[0, 1], [2; 20], rate).unwrap();
        let mut a = fixture.peer(seeder.port());
        let mut b = fixture.peer(seeder.port());
        let started = Instant::now();
        let client = thread::spawn(move || a.download(0).unwrap());
        assert_eq!(b.download(0).unwrap(), fixture.data[..MAX_BLOCK * 2]);
        assert_eq!(client.join().unwrap(), fixture.data[..MAX_BLOCK * 2]);
        // Two simultaneous peers share one second of payload, with at most
        // 100 ms of credit accumulated during the handshakes.
        assert!(started.elapsed() >= Duration::from_millis(880));
        assert_eq!(seeder.uploaded(), rate);
        seeder.set_limit(1);
        let client = thread::spawn(move || b.download(1).unwrap());
        thread::sleep(Duration::from_millis(150));
        assert_eq!(seeder.uploaded(), rate);
        seeder.set_limit(0);
        assert_eq!(client.join().unwrap(), fixture.data[MAX_BLOCK * 2..]);
    }

    #[test]
    fn closes_stalled_connections_on_drop() {
        let fixture = Fixture::new();
        let seeder = Seeder::start(&fixture.meta, &fixture.root, &[0], [2; 20], 1).unwrap();
        let mut peer = fixture.peer(seeder.port());
        let client = thread::spawn(move || peer.download(0));
        thread::sleep(Duration::from_millis(150));
        let started = Instant::now();
        drop(seeder);
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(client.join().unwrap().is_err());
    }
}
