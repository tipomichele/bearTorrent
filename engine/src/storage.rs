//! Verified piece I/O. Only bytes shared with a selected file are stored for skipped files.
use crate::{meta::Meta, sha1};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

pub struct Storage {
    root: PathBuf,
    files: Vec<Entry>,
    piece_length: u64,
    hashes: Vec<[u8; 20]>,
    total: u64,
}

struct Entry {
    start: u64,
    end: u64,
    source: Source,
    owner: PathBuf,
}

enum Source {
    Selected(PathBuf),
    Fragment { cache: PathBuf, visible: PathBuf },
    Padding,
}

impl Storage {
    pub fn open(root: &Path, meta: &Meta, selected: &[usize]) -> io::Result<Self> {
        let root = root.canonicalize()?;
        if !root.is_dir() || selected.is_empty() || meta.piece_length == 0 {
            return Err(ErrorKind::InvalidInput.into());
        }
        let mut wanted = vec![false; meta.files.len()];
        for &index in selected {
            if meta.files.get(index).is_none_or(|file| file.padding) {
                return Err(ErrorKind::InvalidInput.into());
            }
            if wanted[index] {
                return Err(ErrorKind::InvalidInput.into());
            }
            wanted[index] = true;
        }
        let cache = PathBuf::from(format!(
            ".bear-parts-{}",
            meta.info_hash.map(|b| format!("{b:02x}")).join("")
        ));
        let mut files = Vec::with_capacity(meta.files.len());
        let mut start = 0u64;
        for (index, file) in meta.files.iter().enumerate() {
            if file.path.as_os_str().is_empty()
                || file
                    .path
                    .components()
                    .any(|c| !matches!(c, Component::Normal(_)))
                || file.path.starts_with(&cache)
            {
                return Err(ErrorKind::InvalidInput.into());
            }
            let end = start
                .checked_add(file.length)
                .ok_or(ErrorKind::InvalidInput)?;
            let source = if file.padding {
                Source::Padding
            } else if wanted[index] {
                Source::Selected(file.path.clone())
            } else {
                Source::Fragment {
                    cache: cache.join(index.to_string()),
                    visible: file.path.clone(),
                }
            };
            let owner = cache.join("owned").join(index.to_string());
            files.push(Entry {
                start,
                end,
                source,
                owner,
            });
            start = end;
        }
        let piece_length = u64::from(meta.piece_length);
        if start != meta.total || start.div_ceil(piece_length) != meta.pieces.len() as u64 {
            return Err(ErrorKind::InvalidInput.into());
        }
        // Check the whole layout before creating files, including zero-length selections.
        for entry in &files {
            if let Source::Selected(path) | Source::Fragment { cache: path, .. } = &entry.source {
                match open_file(&root, path, false) {
                    Ok(file) if file.metadata()?.len() > entry.end - entry.start => {
                        return Err(ErrorKind::InvalidData.into());
                    }
                    Ok(_) => (),
                    Err(err) if err.kind() == ErrorKind::NotFound => (),
                    Err(err) => return Err(err),
                }
            }
        }
        for entry in &files {
            if let Source::Selected(path) = &entry.source {
                if entry.start == entry.end {
                    if let Err(err) = open_file(&root, path, false) {
                        if err.kind() != ErrorKind::NotFound {
                            return Err(err);
                        }
                        create_file(&root, path)?;
                    }
                }
            }
        }
        Ok(Self {
            root,
            files,
            piece_length,
            hashes: meta.pieces.clone(),
            total: start,
        })
    }

    fn segments(
        &self,
        index: usize,
    ) -> io::Result<impl Iterator<Item = (&Entry, u64, std::ops::Range<usize>)>> {
        if index >= self.hashes.len() {
            return Err(ErrorKind::InvalidInput.into());
        }
        let start = index as u64 * self.piece_length;
        let end = start.saturating_add(self.piece_length).min(self.total);
        let first = self.files.partition_point(|file| file.end <= start);
        Ok(self.files[first..]
            .iter()
            .take_while(move |file| file.start < end)
            .filter(|file| file.start != file.end)
            .map(move |file| {
                let left = start.max(file.start);
                let right = end.min(file.end);
                (
                    file,
                    left - file.start,
                    (left - start) as usize..(right - start) as usize,
                )
            }))
    }

    pub fn read(&self, index: usize) -> io::Result<Vec<u8>> {
        let mut data = Vec::new();
        for (entry, offset, span) in self.segments(index)? {
            data.resize(span.end, 0);
            let mut file = match &entry.source {
                Source::Selected(path) => open_file(&self.root, path, false)?,
                Source::Fragment { cache, visible } => match open_file(&self.root, cache, false) {
                    Err(e) if e.kind() == ErrorKind::NotFound => {
                        open_file(&self.root, visible, false)?
                    }
                    other => other?,
                },
                Source::Padding => continue,
            };
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(&mut data[span])?;
        }
        if sha1::digest(&data) != self.hashes[index] {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok(data)
    }

    pub fn write(&mut self, index: usize, data: &[u8]) -> io::Result<()> {
        let segments = self.segments(index)?;
        let expected = (self.total - index as u64 * self.piece_length).min(self.piece_length);
        if data.len() as u64 != expected || sha1::digest(data) != self.hashes[index] {
            return Err(ErrorKind::InvalidData.into());
        }
        let mut wanted = false;
        for (entry, _, span) in segments {
            match entry.source {
                Source::Selected(_) => wanted = true,
                Source::Padding if data[span].iter().any(|&byte| byte != 0) => {
                    return Err(ErrorKind::InvalidData.into());
                }
                _ => (),
            }
        }
        if !wanted {
            return Err(ErrorKind::InvalidInput.into());
        }
        for (entry, offset, span) in self.segments(index)? {
            let path = match &entry.source {
                Source::Selected(path) => path,
                Source::Fragment { cache, .. } => cache,
                Source::Padding => continue,
            };
            let bytes = &data[span];
            let mut file = match open_file(&self.root, path, true) {
                Ok(mut file) => {
                    if !owned(&self.root, &entry.owner, &file)? {
                        // A pre-existing file can contribute matching bytes, but
                        // the download must never replace its contents.
                        file.seek(SeekFrom::Start(offset))?;
                        let mut existing = vec![0; bytes.len()];
                        if file.read_exact(&mut existing).is_ok() && existing == bytes {
                            continue;
                        }
                        return Err(io::Error::new(
                            ErrorKind::AlreadyExists,
                            "destination file already exists",
                        ));
                    }
                    file
                }
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    let file = create_file(&self.root, path)?;
                    let marker = entry.owner.join(identity(&file)?);
                    create_file(&self.root, &marker)?;
                    file
                }
                Err(e) => return Err(e),
            };
            file.seek(SeekFrom::Start(offset))?;
            file.write_all(bytes)?;
        }
        Ok(())
    }
}

// A torrent may resume a file it created, even across process restarts. A file
// replaced in Finder must not inherit write permission from the previous file.
fn identity(file: &File) -> io::Result<String> {
    let meta = file.metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let created = meta
            .created()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
        Ok(format!(
            "{}-{}-{}",
            meta.dev(),
            meta.ino(),
            created.map_or(0, |time| time.as_nanos())
        ))
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        Ok(meta.creation_time().to_string())
    }
}

fn owned(root: &Path, marker: &Path, file: &File) -> io::Result<bool> {
    match open_file(root, &marker.join(identity(file)?), false) {
        Ok(marker) => Ok(marker.metadata()?.len() == 0),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn create_file(root: &Path, relative: &Path) -> io::Result<File> {
    let path = checked_path(root, relative, true)?;
    OpenOptions::new().write(true).create_new(true).open(path)
}

fn checked_path(root: &Path, relative: &Path, create_dirs: bool) -> io::Result<PathBuf> {
    let mut path = root.to_owned();
    let mut components = relative.components().peekable();
    while let Some(component) = components.next() {
        path.push(component);
        let directory = components.peek().is_some();
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(err) if create_dirs && err.kind() == ErrorKind::NotFound => {
                if !directory {
                    return Ok(path);
                }
                fs::create_dir(&path)?;
                continue;
            }
            Err(err) => return Err(err),
        };
        if directory {
            if !meta.is_dir() {
                return Err(ErrorKind::PermissionDenied.into());
            }
        } else if !meta.is_file() {
            return Err(ErrorKind::PermissionDenied.into());
        }
    }
    Ok(path)
}

fn open_file(root: &Path, relative: &Path, write: bool) -> io::Result<File> {
    let path = checked_path(root, relative, false)?;
    let file = OpenOptions::new().read(true).write(write).open(&path)?;
    // Check the opened object before writing, even if the path changed during open.
    if path.canonicalize()? != path || !file.metadata()?.is_file() {
        return Err(ErrorKind::PermissionDenied.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let actual = file.metadata()?;
        let current = fs::symlink_metadata(&path)?;
        if actual.nlink() != 1 || actual.dev() != current.dev() || actual.ino() != current.ino() {
            return Err(ErrorKind::PermissionDenied.into());
        }
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::File as TorrentFile;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "bear-storage-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn fixture() -> Meta {
        let data = b"abcdefg\0\0hijklm";
        let files = [
            ("first", 3, false),
            ("nested/main", 4, false),
            ("pad", 2, true),
            ("empty", 0, false),
            ("last", 6, false),
        ];
        Meta {
            name: "fixture".into(),
            info_hash: [0; 20],
            piece_length: 5,
            total: data.len() as u64,
            pieces: data.chunks(5).map(sha1::digest).collect(),
            files: files
                .into_iter()
                .map(|(name, length, padding)| TorrentFile {
                    path: name.into(),
                    length,
                    padding,
                })
                .collect(),
            trackers: Vec::new(),
            private: false,
        }
    }

    #[test]
    fn selected_files_and_fragments_survive_restart() {
        let dir = Temp::new();
        let meta = fixture();
        let mut storage = Storage::open(&dir.0, &meta, &[1, 3]).unwrap();
        assert!(dir.0.join("empty").is_file());
        assert!(!dir.0.join("nested/main").exists());
        storage.write(1, b"fg\0\0h").unwrap();
        storage.write(0, b"abcde").unwrap();
        assert_eq!(
            storage.write(2, b"ijklm").unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
        assert_eq!(fs::read(dir.0.join("nested/main")).unwrap(), b"defg");
        for name in ["first", "last", "pad"] {
            assert!(!dir.0.join(name).exists());
        }
        drop(storage);
        let restored = Storage::open(&dir.0, &meta, &[1, 3]).unwrap();
        assert_eq!(restored.read(0).unwrap(), b"abcde");
        assert_eq!(restored.read(1).unwrap(), b"fg\0\0h");
        assert_eq!(
            restored.read(2).unwrap_err().kind(),
            ErrorKind::UnexpectedEof
        );
        fs::write(dir.0.join("nested/main"), b"xxxx").unwrap();
        assert_eq!(restored.read(0).unwrap_err().kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn only_resume_files_created_by_this_torrent() {
        let dir = Temp::new();
        let meta = fixture();
        let mut storage = Storage::open(&dir.0, &meta, &[1]).unwrap();
        storage.write(0, b"abcde").unwrap();
        drop(storage);
        let mut resumed = Storage::open(&dir.0, &meta, &[1]).unwrap();
        resumed.write(1, b"fg\0\0h").unwrap();
        let destination = dir.0.join("nested/main");
        assert_eq!(fs::read(&destination).unwrap(), b"defg");
        let replacement = dir.0.join("replacement");
        fs::write(&replacement, b"mine").unwrap();
        fs::rename(&replacement, &destination).unwrap();
        assert_eq!(
            resumed.write(0, b"abcde").unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(destination).unwrap(), b"mine");
    }

    #[test]
    fn preserves_existing_files_and_reuses_matching_bytes() {
        let dir = Temp::new();
        let meta = fixture();
        let path = dir.0.join("first");
        fs::write(&path, b"xyz").unwrap();
        let mut storage = Storage::open(&dir.0, &meta, &[0, 1]).unwrap();
        assert_eq!(
            storage.write(0, b"abcde").unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&path).unwrap(), b"xyz");
        fs::write(&path, b"abc").unwrap();
        storage.write(0, b"abcde").unwrap();
        assert_eq!(storage.read(0).unwrap(), b"abcde");
        let storage = Storage::open(&dir.0, &meta, &[1]).unwrap();
        assert_eq!(storage.read(0).unwrap(), b"abcde");
    }

    #[test]
    fn invalid_piece_never_writes() {
        let dir = Temp::new();
        let mut meta = fixture();
        meta.pieces[1] = sha1::digest(b"fgXXh");
        let mut storage = Storage::open(&dir.0, &meta, &[1]).unwrap();
        for (index, data) in [
            (0, &b"bad!!"[..]),
            (0, b"abcd"),
            (1, b"fgXXh"),
            (usize::MAX, b"abcde"),
        ] {
            assert!(storage.write(index, data).is_err());
        }
        assert!(storage.read(usize::MAX).is_err());
        assert!(dir.0.read_dir().unwrap().next().is_none());
        assert!(Storage::open(&dir.0, &meta, &[2]).is_err());
        assert!(Storage::open(&dir.0, &meta, &[5]).is_err());
    }

    #[test]
    fn rejects_paths_outside_root() {
        let dir = Temp::new();
        let mut meta = fixture();
        for path in ["../file", "/outside", "dir/../file"] {
            meta.files[1].path = path.into();
            assert!(Storage::open(&dir.0, &meta, &[1]).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn refuses_links_inserted_after_open() {
        let dir = Temp::new();
        let other = Temp::new();
        let meta = fixture();
        let mut storage = Storage::open(&dir.0, &meta, &[1]).unwrap();
        std::os::unix::fs::symlink(&other.0, dir.0.join("nested")).unwrap();
        assert!(storage.write(0, b"abcde").is_err());
        assert!(!other.0.join("main").exists());
        fs::remove_file(dir.0.join("nested")).unwrap();
        fs::create_dir(dir.0.join("nested")).unwrap();
        fs::write(other.0.join("main"), b"data").unwrap();
        fs::hard_link(other.0.join("main"), dir.0.join("nested/main")).unwrap();
        assert!(storage.write(0, b"abcde").is_err());
        assert_eq!(fs::read(other.0.join("main")).unwrap(), b"data");
    }
}
