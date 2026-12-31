//! BitTorrent v1 metainfo. All offsets and sizes refer to the concatenated
//! contents, including padding files. The original file order is significant.
use std::collections::{BTreeMap, HashSet};
use std::io::{self, Error, ErrorKind};
use std::path::PathBuf;

const MAX_BYTES: usize = 10 * 1024 * 1024;
const MAX_PIECE: u32 = 16 * 1024 * 1024;
const MAX_FILES: usize = 100_000;
const MAX_PATH: usize = 1024;
const MAX_DEPTH: usize = 32;
const MAX_VALUES: usize = 500_000;

#[derive(Debug, Clone)]
pub struct Meta {
    pub name: String,
    pub info_hash: [u8; 20],
    pub piece_length: u32,
    pub pieces: Vec<[u8; 20]>,
    pub files: Vec<File>,
    pub total: u64,
    pub trackers: Vec<String>,
    pub private: bool,
}

#[derive(Debug, Clone)]
pub struct File {
    pub path: PathBuf,
    pub length: u64,
    pub padding: bool,
}

fn invalid(message: &'static str) -> Error {
    Error::new(ErrorKind::InvalidData, message)
}

pub(crate) type Dict<'a> = BTreeMap<&'a [u8], Value<'a>>;

pub(crate) enum Value<'a> {
    Bytes(&'a [u8]),
    Integer(i64),
    List(Vec<Value<'a>>),
    Dictionary(Dict<'a>, &'a [u8]),
}

impl<'a> Value<'a> {
    pub(crate) fn bytes(&self) -> io::Result<&'a [u8]> {
        match self {
            Self::Bytes(bytes) => Ok(bytes),
            _ => Err(invalid("expected byte string")),
        }
    }

    pub(crate) fn string(&self) -> io::Result<&'a str> {
        std::str::from_utf8(self.bytes()?).map_err(|_| invalid("invalid UTF-8"))
    }

    pub(crate) fn length(&self) -> io::Result<u64> {
        match self {
            Self::Integer(n) if *n >= 0 => Ok(*n as u64),
            _ => Err(invalid("expected non-negative integer")),
        }
    }

    pub(crate) fn list(&self) -> io::Result<&[Self]> {
        match self {
            Self::List(values) => Ok(values),
            _ => Err(invalid("expected list")),
        }
    }

    pub(crate) fn dictionary(&self) -> io::Result<(&Dict<'a>, &'a [u8])> {
        match self {
            Self::Dictionary(fields, encoded) => Ok((fields, encoded)),
            _ => Err(invalid("expected dictionary")),
        }
    }
}

struct Decoder<'a> {
    rest: &'a [u8],
    remaining: usize,
}

impl<'a> Decoder<'a> {
    fn number(&mut self, delimiter: u8) -> io::Result<i64> {
        let end = self
            .rest
            .iter()
            .position(|&b| b == delimiter)
            .ok_or_else(|| invalid("unterminated number"))?;
        let text = std::str::from_utf8(&self.rest[..end]).map_err(|_| invalid("invalid number"))?;
        if text.starts_with('+')
            || text.starts_with("-0")
            || (text.len() > 1 && text.starts_with('0'))
        {
            return Err(invalid("non-canonical number"));
        }
        self.rest = &self.rest[end + 1..];
        text.parse().map_err(|_| invalid("invalid number"))
    }

    fn bytes(&mut self) -> io::Result<&'a [u8]> {
        let len =
            usize::try_from(self.number(b':')?).map_err(|_| invalid("invalid string length"))?;
        if len > self.rest.len() {
            return Err(invalid("truncated byte string"));
        }
        let (bytes, rest) = self.rest.split_at(len);
        self.rest = rest;
        Ok(bytes)
    }

    fn value(&mut self, depth: usize) -> io::Result<Value<'a>> {
        if depth > MAX_DEPTH || self.remaining == 0 {
            return Err(invalid("metainfo nesting or value limit exceeded"));
        }
        self.remaining -= 1;
        let start = self.rest;
        match start.first() {
            Some(b'0'..=b'9') => Ok(Value::Bytes(self.bytes()?)),
            Some(b'i') => {
                self.rest = &start[1..];
                Ok(Value::Integer(self.number(b'e')?))
            }
            Some(b'l') => {
                self.rest = &start[1..];
                let mut items = Vec::new();
                while !self.rest.starts_with(b"e") {
                    items.push(self.value(depth + 1)?);
                }
                self.rest = &self.rest[1..];
                Ok(Value::List(items))
            }
            Some(b'd') => {
                self.rest = &start[1..];
                let mut fields = BTreeMap::new();
                while !self.rest.starts_with(b"e") {
                    let key = self.bytes()?;
                    if fields.insert(key, self.value(depth + 1)?).is_some() {
                        return Err(invalid("duplicate dictionary key"));
                    }
                }
                self.rest = &self.rest[1..];
                Ok(Value::Dictionary(
                    fields,
                    &start[..start.len() - self.rest.len()],
                ))
            }
            _ => Err(invalid("invalid or truncated bencode")),
        }
    }
}

fn required<'a, 'b>(dict: &'b Dict<'a>, key: &[u8]) -> io::Result<&'b Value<'a>> {
    dict.get(key)
        .ok_or_else(|| invalid("missing metainfo field"))
}

fn component(value: &Value<'_>) -> io::Result<String> {
    let name = value.string()?;
    // Reject both POSIX and Windows escape routes even on Unix. Windows also
    // interprets device names with extensions and trims trailing dots/spaces.
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(
                &stem[3..],
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            );
    if name.is_empty()
        || name.len() > 255
        || name.ends_with([' ', '.'])
        || device
        || name
            .chars()
            .any(|c| c.is_control() || "/\\:*?\"<>|".contains(c))
    {
        return Err(invalid("unsafe file name"));
    }
    Ok(name.to_owned())
}

fn files(info: &Dict<'_>, name: &str) -> io::Result<Vec<File>> {
    let entries = match (
        info.get(b"length".as_slice()),
        info.get(b"files".as_slice()),
    ) {
        (Some(length), None) => {
            return Ok(vec![File {
                path: PathBuf::from(name),
                length: length.length()?,
                padding: false,
            }])
        }
        (None, Some(files)) => files.list()?,
        _ => return Err(invalid("expected either length or files")),
    };
    if entries.is_empty() || entries.len() > MAX_FILES {
        return Err(invalid("invalid number of files"));
    }
    let mut files = Vec::with_capacity(entries.len());
    let mut paths = Vec::with_capacity(entries.len());
    for item in entries {
        let (fields, _) = item.dictionary()?;
        let parts = fields
            .get(b"path.utf-8".as_slice())
            .unwrap_or(required(fields, b"path")?)
            .list()?;
        if parts.is_empty() {
            return Err(invalid("missing file path"));
        }
        let mut path = PathBuf::from(name);
        for part in parts {
            path.push(component(part)?);
            if path.as_os_str().len() > MAX_PATH {
                return Err(invalid("file path too long"));
            }
        }
        let attrs = fields
            .get(b"attr".as_slice())
            .map(Value::bytes)
            .transpose()?
            .unwrap_or_default();
        if attrs.contains(&b'l') || fields.contains_key(b"symlink path".as_slice()) {
            return Err(invalid("symbolic links are not supported"));
        }
        let padding = attrs.contains(&b'p');
        if !padding {
            paths.push(PathBuf::from(path.to_string_lossy().to_lowercase()));
        }
        files.push(File {
            path,
            length: required(fields, b"length")?.length()?,
            padding,
        });
    }
    // Sorting by path components puts descendants directly after their parent.
    paths.sort_unstable();
    if paths.windows(2).any(|pair| pair[1].starts_with(&pair[0])) {
        return Err(invalid("conflicting file paths"));
    }
    Ok(files)
}

fn trackers(root: &Dict<'_>) -> io::Result<Vec<String>> {
    let mut urls = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |value: &Value<'_>| -> io::Result<()> {
        let url = value.string()?;
        if url.len() > 8192 || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(invalid("invalid tracker URL"));
        }
        if !url.is_empty() && seen.insert(url.to_owned()) {
            urls.push(url.to_owned());
        }
        Ok(())
    };
    if let Some(tiers) = root.get(b"announce-list".as_slice()) {
        for tier in tiers.list()? {
            for url in tier.list()? {
                add(url)?;
            }
        }
    }
    if let Some(url) = root.get(b"announce".as_slice()) {
        add(url)?;
    }
    Ok(urls)
}

pub(crate) fn decode(data: &[u8]) -> io::Result<Value<'_>> {
    if data.len() > MAX_BYTES {
        return Err(invalid("metainfo exceeds 10 MiB"));
    }
    let mut decoder = Decoder {
        rest: data,
        remaining: MAX_VALUES,
    };
    let value = decoder.value(0)?;
    if !decoder.rest.is_empty() {
        return Err(invalid("trailing data"));
    }
    Ok(value)
}

pub fn parse(data: &[u8]) -> io::Result<Meta> {
    let value = decode(data)?;
    let (root, _) = value.dictionary()?;
    let (info, raw_info) = required(root, b"info")?.dictionary()?;
    let name = component(
        info.get(b"name.utf-8".as_slice())
            .unwrap_or(required(info, b"name")?),
    )?;
    let piece_length = u32::try_from(required(info, b"piece length")?.length()?)
        .map_err(|_| invalid("invalid piece length"))?;
    if !(1..=MAX_PIECE).contains(&piece_length) {
        return Err(invalid("invalid piece length"));
    }
    let files = files(info, &name)?;
    let total = files.iter().try_fold(0u64, |sum, file| {
        sum.checked_add(file.length)
            .ok_or_else(|| invalid("torrent size overflow"))
    })?;
    let hashes = required(info, b"pieces")?.bytes()?;
    if total == 0
        || hashes.len() % 20 != 0
        || total.div_ceil(u64::from(piece_length)) != (hashes.len() / 20) as u64
    {
        return Err(invalid("piece count does not match torrent size"));
    }
    let pieces = hashes
        .chunks_exact(20)
        .map(|chunk| chunk.try_into().unwrap())
        .collect();
    Ok(Meta {
        name,
        info_hash: crate::sha1::digest(raw_info),
        piece_length,
        pieces,
        files,
        total,
        trackers: trackers(root)?,
        private: match info.get(b"private".as_slice()) {
            None | Some(Value::Integer(0)) => false,
            Some(Value::Integer(1)) => true,
            _ => return Err(invalid("invalid private flag")),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SINGLE: &[u8] =
        b"d6:lengthi3e4:name3:abc12:piece lengthi4e6:pieces20:01234567890123456789e";

    fn torrent(info: &[u8]) -> Vec<u8> {
        [b"d4:info".as_slice(), info, b"e"].concat()
    }

    fn multi(files: &str) -> Vec<u8> {
        torrent(
            format!(
                "d5:filesl{files}e4:name4:root12:piece lengthi4e6:pieces20:01234567890123456789e"
            )
            .as_bytes(),
        )
    }

    #[test]
    fn hashes_original_info_and_preserves_binary_hashes() {
        let mut info = SINGLE.to_vec();
        let offset = info.len() - 21;
        info[offset] = 0xff;
        info[offset + 1] = 0;
        let meta = parse(&torrent(&info)).unwrap();
        assert_eq!(meta.info_hash, crate::sha1::digest(&info));
        assert_eq!(meta.pieces[0], info[offset..offset + 20]);
        assert_eq!(meta.files[0].path, PathBuf::from("abc"));
        assert_eq!(meta.total, 3);
        assert_eq!(meta.piece_length, 4);
    }

    #[test]
    fn deduplicates_trackers_in_tier_order() {
        let mut data =
            b"d8:announce8:http://a13:announce-listll7:udp://b8:http://ael7:udp://bee4:info"
                .to_vec();
        data.extend_from_slice(SINGLE);
        data.push(b'e');
        let meta = parse(&data).unwrap();
        assert_eq!(meta.trackers, ["udp://b", "http://a"]);
        assert_eq!(meta.info_hash, crate::sha1::digest(SINGLE));
    }

    #[test]
    fn preserves_order_padding_and_empty_files() {
        let data = multi(concat!(
            "d6:lengthi3e4:pathl3:sub1:zee",
            "d4:attr1:p6:lengthi1e4:pathl4:.pad1:1ee",
            "d6:lengthi0e4:pathl1:aee",
        ));
        let meta = parse(&data).unwrap();
        assert_eq!(meta.total, 4);
        assert_eq!(meta.files[0].path, PathBuf::from("root/sub/z"));
        assert!(meta.files[1].padding);
        assert_eq!(meta.files[2].length, 0);
    }

    #[test]
    fn rejects_unsafe_paths_and_collisions() {
        for name in [
            "", ".", "..", "/root", "a/b", "a\\b", "C:drive", "a\0b", "aux.dat", "folder.",
        ] {
            let data = multi(&format!("d6:lengthi3e4:pathl{}:{name}ee", name.len()));
            assert!(parse(&data).is_err(), "{name:?}");
        }
        for path in ["1:a", "1:A", "1:a1:b"] {
            let data = multi(&format!(
                "d6:lengthi2e4:pathl1:aeed6:lengthi1e4:pathl{path}ee"
            ));
            assert!(parse(&data).is_err());
        }
    }

    #[test]
    fn rejects_bad_piece_layout_and_ambiguous_files() {
        for info in [
            "d6:lengthi5e4:name1:a12:piece lengthi4e6:pieces20:01234567890123456789e",
            "d6:lengthi3e4:name1:a12:piece lengthi0e6:pieces20:01234567890123456789e",
            "d6:lengthi3e4:name1:a12:piece lengthi4e6:pieces19:0123456789012345678e",
            "d5:filesle6:lengthi3e4:name1:a12:piece lengthi4e6:pieces20:01234567890123456789e",
        ] {
            assert!(parse(&torrent(info.as_bytes())).is_err());
        }
    }

    #[test]
    fn rejects_truncation_duplicates_and_invalid_bencode() {
        let full = torrent(SINGLE);
        for end in 0..full.len() {
            assert!(parse(&full[..end]).is_err());
        }
        for input in [
            "i-0e",
            "i01e",
            "i+1e",
            "02:ab",
            "999999999999999999999:",
            "d1:ai1e1:ai2ee",
            "dee",
        ] {
            assert!(decode(input.as_bytes()).is_err(), "{input}");
        }
        assert!(decode("l".repeat(MAX_DEPTH + 1).as_bytes()).is_err());
    }
}
