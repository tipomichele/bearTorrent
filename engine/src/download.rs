use crate::{meta::Meta, peer::Peer, storage::Storage};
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

    pub fn progress(&self) -> Progress {
        self.progress
    }

    pub fn connect(&mut self, address: SocketAddr, peer_id: [u8; 20]) -> io::Result<()> {
        self.peer = Some(Peer::connect(address, &self.meta, peer_id)?);
        Ok(())
    }

    /// Probe up to four addresses concurrently. Consume one result per call
    /// so the host can cancel between probes. Keep other results for later.
    pub fn next_peer(&mut self, addresses: &[SocketAddr], id: [u8; 20]) -> io::Result<()> {
        let index = self.pending.front().ok_or(io::ErrorKind::InvalidInput)?.0;
        self.peer = None;
        self.candidates.extend(addresses);
        while self.connecting < 4 {
            let Some(address) = self.candidates.pop_front() else {
                break;
            };
            let meta = Arc::clone(&self.meta);
            let tx = self.sender.clone();
            std::thread::Builder::new()
                .name("bear-peer".into())
                .spawn(move || {
                    let result = Peer::connect(address, &meta, id).and_then(|mut peer| {
                        peer.wait_ready(index)?;
                        Ok(peer)
                    });
                    let _ = tx.send(result);
                })?;
            self.connecting += 1;
        }
        if self.connecting == 0 {
            return Err(io::ErrorKind::NotConnected.into());
        }
        let result = self
            .connections
            .recv()
            .map_err(|_| io::ErrorKind::ConnectionAborted)?;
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
                        self.storage.write(index, &data)?;
                        self.progress.received += data.len() as u64;
                    }
                    Err(e) => {
                        if e.kind() != io::ErrorKind::NotFound {
                            self.peer = None;
                        }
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
