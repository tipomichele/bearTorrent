use crate::{meta::Meta, peer::Peer, storage::Storage};
use std::{collections::VecDeque, io, net::SocketAddr, path::Path};

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub verified: u64,
    pub total: u64,
    pub received: u64,
}

pub struct Download {
    meta: Meta,
    storage: Storage,
    pending: VecDeque<(usize, u64)>,
    progress: Progress,
    peer: Option<Peer>,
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
        Ok(Self {
            meta,
            storage,
            pending,
            progress: Progress {
                verified: 0,
                total,
                received: 0,
            },
            peer: None,
        })
    }

    pub fn progress(&self) -> Progress {
        self.progress
    }

    pub fn connect(&mut self, address: SocketAddr, peer_id: [u8; 20]) -> io::Result<()> {
        self.peer = Some(Peer::connect(address, &self.meta, peer_id)?);
        Ok(())
    }

    pub fn disconnect(&mut self) {
        self.peer = None;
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
                            self.disconnect();
                        }
                        return Err(e);
                    }
                }
            }
            Err(e) => return Err(e),
        }
        self.pending.pop_front();
        self.progress.verified += bytes;
        Ok(self.progress)
    }
}
