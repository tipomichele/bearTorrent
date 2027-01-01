use crate::{
    meta::Meta,
    peer::{Cancellation, Peer, CANCEL_POLL},
    storage::Storage,
};
use std::{
    collections::VecDeque,
    io,
    net::{SocketAddr, TcpListener},
    path::{Path, PathBuf},
    sync::{mpsc, Arc},
};

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub verified: u64,
    pub total: u64,
    pub received: u64,
    pub checked: u64,
}

pub struct Download {
    meta: Arc<Meta>,
    storage: Storage,
    pending: VecDeque<(usize, u64)>,
    progress: Progress,
    peer: Option<Peer>,
    cancel: Cancellation,
    candidates: VecDeque<SocketAddr>,
    connections: mpsc::Receiver<io::Result<Peer>>,
    sender: mpsc::Sender<io::Result<Peer>>,
    connecting: usize,
    listener: Option<TcpListener>,
    root: PathBuf,
    selected: Vec<usize>,
}

impl Download {
    pub fn open(meta: Meta, root: &Path, selected: &[usize]) -> io::Result<Self> {
        if meta.piece_length == 0
            || meta.piece_length > 16 * 1024 * 1024
            || meta.total.div_ceil(u64::from(meta.piece_length)) != meta.pieces.len() as u64
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut wanted = vec![false; meta.files.len()];
        for &index in selected {
            if index >= wanted.len() || meta.files[index].padding || wanted[index] {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid file selection",
                ));
            }
            wanted[index] = true;
        }
        if selected.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "empty file selection",
            ));
        }

        // Count only selected bytes, even when one piece spans several files.
        let mut pending = VecDeque::new();
        let mut offset = 0u64;
        let mut total = 0;
        let size = u64::from(meta.piece_length);
        for (file, selected) in meta.files.iter().zip(wanted) {
            let end = offset
                .checked_add(file.length)
                .ok_or(io::ErrorKind::InvalidInput)?;
            if selected {
                total += file.length;
                while offset < end {
                    let index = (offset / size) as usize;
                    let bytes = (size - offset % size).min(end - offset);
                    match pending.back_mut() {
                        Some((last, count)) if *last == index => *count += bytes,
                        _ => pending.push_back((index, bytes)),
                    }
                    offset += bytes;
                }
            }
            offset = end;
        }
        let storage = Storage::open(root, &meta, selected)?;
        let (sender, connections) = mpsc::channel();
        Ok(Self {
            meta: Arc::new(meta),
            storage,
            pending,
            progress: Progress {
                verified: 0,
                total,
                received: 0,
                checked: 0,
            },
            peer: None,
            cancel: Cancellation::default(),
            candidates: VecDeque::new(),
            connections,
            sender,
            connecting: 0,
            listener: None,
            root: root.to_owned(),
            selected: selected.to_vec(),
        })
    }

    pub fn listen(&mut self) -> io::Result<u16> {
        if self.listener.is_none() {
            self.listener = Some(TcpListener::bind("0.0.0.0:0")?);
        }
        Ok(self.listener.as_ref().unwrap().local_addr()?.port())
    }

    pub fn seed(&mut self, peer_id: [u8; 20], limit: u64) -> io::Result<crate::upload::Seeder> {
        if !self.pending.is_empty() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let listener = self.listener.take().ok_or(io::ErrorKind::NotConnected)?;
        self.disconnect();
        crate::upload::Seeder::start_verified(
            listener,
            &self.meta,
            &self.root,
            &self.selected,
            peer_id,
            limit,
        )
    }

    pub fn cancel_handle(&self) -> Cancellation {
        self.cancel.clone()
    }

    pub fn progress(&self) -> Progress {
        self.progress
    }

    pub fn connect(&mut self, address: SocketAddr, peer_id: [u8; 20]) -> io::Result<()> {
        self.peer = Some(Peer::connect_with_cancel(
            address,
            &self.meta,
            peer_id,
            self.cancel.clone(),
        )?);
        Ok(())
    }

    /// Probe up to four addresses concurrently. Consume one result per call
    /// so the host can cancel between probes. Keep other results for later.
    pub fn next_peer(&mut self, addresses: &[SocketAddr], id: [u8; 20]) -> io::Result<()> {
        self.cancel.check()?;
        let index = self.pending.front().ok_or(io::ErrorKind::InvalidInput)?.0;
        self.peer = None;
        self.candidates.extend(addresses);
        while self.connecting < 4 {
            let Some(address) = self.candidates.pop_front() else {
                break;
            };
            let meta = Arc::clone(&self.meta);
            let tx = self.sender.clone();
            let cancel = self.cancel.clone();
            std::thread::Builder::new()
                .name("bear-peer".into())
                .spawn(move || {
                    let result = Peer::connect_with_cancel(address, &meta, id, cancel).and_then(
                        |mut peer| {
                            peer.wait_ready(index)?;
                            Ok(peer)
                        },
                    );
                    let _ = tx.send(result);
                })?;
            self.connecting += 1;
        }
        if self.connecting == 0 {
            return Err(io::ErrorKind::NotConnected.into());
        }
        let result = loop {
            self.cancel.check()?;
            match self.connections.recv_timeout(CANCEL_POLL) {
                Ok(result) => break result,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(io::ErrorKind::ConnectionAborted.into())
                }
            }
        };
        self.cancel.check()?;
        self.connecting -= 1;
        self.peer = Some(result.map_err(|e| io::Error::new(io::ErrorKind::ConnectionAborted, e))?);
        Ok(())
    }

    pub fn disconnect(&mut self) {
        self.peer = None;
        self.candidates.clear();
        (self.sender, self.connections) = mpsc::channel();
        self.connecting = 0;
    }

    /// Verify or fetch one piece. Call off the UI thread. The host can pause
    /// between calls and retry with another peer without losing progress.
    pub fn step(&mut self) -> io::Result<Progress> {
        self.cancel.check()?;
        let Some(&(index, bytes)) = self.pending.front() else {
            return Ok(self.progress);
        };
        match self.storage.read(index) {
            Ok(_) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound
                        | io::ErrorKind::UnexpectedEof
                        | io::ErrorKind::InvalidData
                ) =>
            {
                let peer = self
                    .peer
                    .as_mut()
                    .ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))?;
                match peer.download(index) {
                    Ok(data) => {
                        self.cancel.check()?;
                        self.storage.write(index, &data)?;
                        self.progress.received += data.len() as u64;
                    }
                    Err(e) => {
                        if e.kind() != io::ErrorKind::NotFound {
                            self.peer = None;
                        }
                        self.cancel.check()?;
                        return Err(if e.kind() == io::ErrorKind::NotFound {
                            e
                        } else {
                            io::Error::new(io::ErrorKind::ConnectionAborted, e)
                        });
                    }
                }
            }
            Err(e) => return Err(e),
        }
        self.pending.pop_front();
        self.progress.verified += bytes;
        let length = u64::from(self.meta.piece_length);
        self.progress.checked += (self.meta.total - index as u64 * length).min(length);
        Ok(self.progress)
    }
}

impl Drop for Download {
    fn drop(&mut self) {
        // A host that frees a finished download may still have pending probes.
        self.cancel.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{meta::File, sha1};
    use std::{
        fs,
        io::{Read, Write},
        thread,
        time::{Duration, Instant},
    };

    fn exercise_stalled_peer(stall_at_handshake: bool) {
        let root = std::env::temp_dir().join(format!(
            "bear-cancel-{}-{stall_at_handshake}",
            std::process::id()
        ));
        fs::create_dir(&root).unwrap();
        let meta = Meta {
            name: "sample".into(),
            info_hash: [1; 20],
            piece_length: 16_384,
            pieces: vec![sha1::digest(b"ok")],
            files: vec![File {
                path: "sample".into(),
                length: 2,
                padding: false,
            }],
            total: 2,
            private: true,
            trackers: vec![],
        };
        let mut download = Download::open(meta, &root, &[0]).unwrap();
        let cancel = download.cancel_handle();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let result = if stall_at_handshake {
                download.next_peer(&[address], [2; 20])
            } else {
                download.next_peer(&[address], [2; 20]).unwrap();
                download.step().map(|_| ())
            };
            tx.send((result, download.progress())).unwrap();
        });
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut handshake = [0; 68];
        socket.read_exact(&mut handshake).unwrap();
        if !stall_at_handshake {
            handshake[48..].fill(3);
            socket.write_all(&handshake).unwrap();
            socket.read_exact(&mut [0; 5]).unwrap();
            socket
                .write_all(&[0, 0, 0, 2, 5, 0x80, 0, 0, 0, 1, 1])
                .unwrap();
            socket.read_exact(&mut [0; 17]).unwrap();
            // Start a piece message, then leave its payload incomplete.
            socket
                .write_all(&[0, 0, 0, 11, 7, 0, 0, 0, 0, 0, 0, 0, 0, b'o'])
                .unwrap();
        }
        // A polling interval must not be mistaken for a peer timeout.
        assert!(matches!(
            rx.recv_timeout(CANCEL_POLL * 2),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        let start = Instant::now();
        cancel.cancel();
        let (result, progress) = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert_eq!(progress.verified, 0);
        assert_eq!(progress.received, 0);
        worker.join().unwrap();
        assert_eq!(socket.read(&mut [0; 1]).unwrap(), 0);
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(!root.join("sample").exists());
        fs::remove_dir(&root).unwrap();
    }

    #[test]
    fn cancellation_interrupts_stalled_probe() {
        exercise_stalled_peer(true);
    }

    #[test]
    fn cancellation_interrupts_incomplete_piece_without_writing() {
        exercise_stalled_peer(false);
    }
}
