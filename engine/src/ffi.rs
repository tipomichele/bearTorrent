// The C contract in bear_engine.h requires valid, exclusively owned handles.
use crate::{
    download::{Download, Progress},
    meta::{self, Meta},
    peer::Cancellation,
    upload::Seeder,
};
use std::{
    ffi::{c_char, CStr, CString},
    io,
    net::{SocketAddr, ToSocketAddrs},
    path::Path,
    ptr, slice,
};

const OK: i32 = 0;
const INVALID: i32 = 1;
const IO: i32 = 2;
const NEED_PEER: i32 = 3;
const UNAVAILABLE: i32 = 4;
const NETWORK: i32 = 5;
const CANCELLED: i32 = 6;

#[repr(C)]
struct BearFile {
    path: *const u8,
    path_len: usize,
    length: u64,
    padding: bool,
}

#[no_mangle]
unsafe extern "C" fn bear_parse(data: *const u8, len: usize) -> *mut Meta {
    if data.is_null() || len == 0 || len > 10 * 1024 * 1024 {
        return ptr::null_mut();
    }
    match meta::parse(slice::from_raw_parts(data, len)) {
        Ok(meta) => Box::into_raw(Box::new(meta)),
        Err(_) => ptr::null_mut(),
    }
}

#[no_mangle]
unsafe extern "C" fn bear_meta_free(meta: *mut Meta) {
    if !meta.is_null() {
        drop(Box::from_raw(meta));
    }
}

#[no_mangle]
unsafe extern "C" fn bear_file_count(meta: *const Meta) -> usize {
    meta.as_ref().map_or(0, |m| m.files.len())
}

#[no_mangle]
unsafe extern "C" fn bear_file(meta: *const Meta, index: usize, out: *mut BearFile) -> i32 {
    let Some(file) = meta.as_ref().and_then(|m| m.files.get(index)) else {
        return INVALID;
    };
    let Some(path) = file.path.to_str() else {
        return INVALID;
    };
    if out.is_null() {
        return INVALID;
    }
    out.write(BearFile {
        path: path.as_ptr(),
        path_len: path.len(),
        length: file.length,
        padding: file.padding,
    });
    OK
}

#[no_mangle]
unsafe extern "C" fn bear_open(
    meta: *const Meta,
    root: *const c_char,
    selected: *const usize,
    count: usize,
) -> *mut Download {
    let Some(meta) = meta.as_ref() else {
        return ptr::null_mut();
    };
    if root.is_null() || selected.is_null() || count == 0 || count > meta.files.len() {
        return ptr::null_mut();
    }
    let Ok(root) = CStr::from_ptr(root).to_str() else {
        return ptr::null_mut();
    };
    if !Path::new(root).is_absolute() {
        return ptr::null_mut();
    }
    let selected = slice::from_raw_parts(selected, count);
    match Download::open(meta.clone(), Path::new(root), selected) {
        Ok(download) => Box::into_raw(Box::new(download)),
        Err(_) => ptr::null_mut(),
    }
}

#[no_mangle]
unsafe extern "C" fn bear_download_free(download: *mut Download) {
    if !download.is_null() {
        drop(Box::from_raw(download));
    }
}

#[no_mangle]
unsafe extern "C" fn bear_download_cancel_handle(download: *const Download) -> *mut Cancellation {
    match download.as_ref() {
        Some(download) => Box::into_raw(Box::new(download.cancel_handle())),
        None => ptr::null_mut(),
    }
}

#[no_mangle]
unsafe extern "C" fn bear_cancel(handle: *const Cancellation) {
    if let Some(handle) = handle.as_ref() {
        handle.cancel();
    }
}

#[no_mangle]
unsafe extern "C" fn bear_cancel_free(handle: *mut Cancellation) {
    if !handle.is_null() {
        drop(Box::from_raw(handle));
    }
}

#[no_mangle]
unsafe extern "C" fn bear_connect(
    download: *mut Download,
    address: *const c_char,
    peer_id: *const u8,
) -> i32 {
    let Some(download) = download.as_mut() else {
        return INVALID;
    };
    if address.is_null() || peer_id.is_null() {
        return INVALID;
    }
    let Ok(address) = CStr::from_ptr(address).to_str() else {
        return INVALID;
    };
    let Ok(address) = address.parse() else {
        return INVALID;
    };
    let id = slice::from_raw_parts(peer_id, 20).try_into().unwrap();
    match download.connect(address, id) {
        Ok(()) => OK,
        Err(e) if e.kind() == io::ErrorKind::Interrupted => CANCELLED,
        Err(_) => NETWORK,
    }
}

#[no_mangle]
unsafe extern "C" fn bear_disconnect(download: *mut Download) {
    if let Some(download) = download.as_mut() {
        download.disconnect();
    }
}

#[no_mangle]
unsafe extern "C" fn bear_step(download: *mut Download, out: *mut Progress) -> i32 {
    let Some(download) = download.as_mut() else {
        return INVALID;
    };
    if out.is_null() {
        return INVALID;
    }
    let result = download.step();
    out.write(download.progress());
    match result {
        Ok(_) => OK,
        Err(e) => match e.kind() {
            io::ErrorKind::Interrupted => CANCELLED,
            io::ErrorKind::NotConnected => NEED_PEER,
            io::ErrorKind::NotFound => UNAVAILABLE,
            io::ErrorKind::UnexpectedEof
            | io::ErrorKind::InvalidData
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::TimedOut
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::WouldBlock => NETWORK,
            _ => IO,
        },
    }
}

#[no_mangle]
unsafe extern "C" fn bear_info_hash(meta: *const Meta) -> *const u8 {
    meta.as_ref().map_or(ptr::null(), |m| m.info_hash.as_ptr())
}

#[no_mangle]
unsafe extern "C" fn bear_name(meta: *const Meta, len: *mut usize) -> *const u8 {
    let (Some(meta), Some(len)) = (meta.as_ref(), len.as_mut()) else {
        return ptr::null();
    };
    *len = meta.name.len();
    meta.name.as_ptr()
}

#[no_mangle]
unsafe extern "C" fn bear_tracker_count(meta: *const Meta) -> usize {
    meta.as_ref().map_or(0, |m| m.trackers.len())
}

#[no_mangle]
unsafe extern "C" fn bear_announce(
    meta: *const Meta,
    index: usize,
    peer_id: *const u8,
    stats: crate::tracker::Announce,
) -> *mut c_char {
    let Some(meta) = meta.as_ref() else {
        return ptr::null_mut();
    };
    let Some(tracker) = meta.trackers.get(index) else {
        return ptr::null_mut();
    };
    if peer_id.is_null() {
        return ptr::null_mut();
    }
    let id = slice::from_raw_parts(peer_id, 20).try_into().unwrap();
    crate::tracker::announce(meta, tracker, id, stats)
        .and_then(|url| CString::new(url).ok())
        .map_or(ptr::null_mut(), CString::into_raw)
}

#[no_mangle]
unsafe extern "C" fn bear_url_free(url: *mut c_char) {
    if !url.is_null() {
        drop(CString::from_raw(url));
    }
}

#[repr(C)]
struct BearAddress {
    text: [c_char; 22],
}

#[no_mangle]
unsafe extern "C" fn bear_peers(
    data: *const u8,
    len: usize,
    out: *mut BearAddress,
    capacity: usize,
) -> usize {
    if data.is_null() || out.is_null() || len == 0 || len > 1024 * 1024 {
        return 0;
    }
    let Ok(peers) = crate::tracker::peers(slice::from_raw_parts(data, len)) else {
        return 0;
    };
    write_addresses(&peers, out, capacity)
}

unsafe fn write_addresses(peers: &[SocketAddr], out: *mut BearAddress, capacity: usize) -> usize {
    if out.is_null() {
        return 0;
    }
    for (index, peer) in peers.iter().take(capacity).enumerate() {
        let mut address = BearAddress { text: [0; 22] };
        for (dst, byte) in address.text.iter_mut().zip(peer.to_string().bytes()) {
            *dst = byte as c_char;
        }
        out.add(index).write(address);
    }
    peers.len().min(capacity)
}

#[no_mangle]
unsafe extern "C" fn bear_total(meta: *const Meta) -> u64 {
    meta.as_ref().map_or(0, |m| m.total)
}

#[no_mangle]
unsafe extern "C" fn bear_listen(download: *mut Download) -> u16 {
    download.as_mut().and_then(|d| d.listen().ok()).unwrap_or(0)
}

#[no_mangle]
unsafe extern "C" fn bear_seed(
    download: *mut Download,
    peer_id: *const u8,
    limit: u64,
) -> *mut Seeder {
    let Some(download) = download.as_mut() else {
        return ptr::null_mut();
    };
    if peer_id.is_null() {
        return ptr::null_mut();
    }
    let id = slice::from_raw_parts(peer_id, 20).try_into().unwrap();
    download
        .seed(id, limit)
        .map_or(ptr::null_mut(), |s| Box::into_raw(Box::new(s)))
}

#[no_mangle]
unsafe extern "C" fn bear_seed_free(seed: *mut Seeder) {
    if !seed.is_null() {
        drop(Box::from_raw(seed));
    }
}

#[no_mangle]
unsafe extern "C" fn bear_seed_limit(seed: *mut Seeder, limit: u64) {
    if let Some(seed) = seed.as_ref() {
        seed.set_limit(limit);
    }
}

#[no_mangle]
unsafe extern "C" fn bear_seed_uploaded(seed: *const Seeder) -> u64 {
    seed.as_ref().map_or(0, Seeder::uploaded)
}

#[no_mangle]
unsafe extern "C" fn bear_seed_peers(seed: *const Seeder) -> usize {
    seed.as_ref().map_or(0, Seeder::peers)
}

#[no_mangle]
unsafe extern "C" fn bear_udp(
    meta: *const Meta,
    index: usize,
    peer_id: *const u8,
    stats: crate::tracker::Announce,
    out: *mut BearAddress,
    capacity: usize,
) -> usize {
    let Some(meta) = meta.as_ref() else { return 0 };
    let Some(url) = meta.trackers.get(index) else {
        return 0;
    };
    if peer_id.is_null() || !url.starts_with("udp://") {
        return 0;
    }
    let id = slice::from_raw_parts(peer_id, 20).try_into().unwrap();
    let Ok(peers) = crate::udp::announce(
        url,
        meta.info_hash,
        id,
        stats.port,
        stats.downloaded,
        stats.uploaded,
        stats.left,
    ) else {
        return 0;
    };
    write_addresses(&peers, out, capacity)
}

#[no_mangle]
unsafe extern "C" fn bear_dht(
    meta: *const Meta,
    node_id: *const u8,
    out: *mut BearAddress,
    capacity: usize,
) -> usize {
    let Some(meta) = meta.as_ref() else { return 0 };
    if meta.private || node_id.is_null() {
        return 0;
    }
    let id = slice::from_raw_parts(node_id, 20).try_into().unwrap();
    let bootstrap: Vec<_> = [
        "router.bittorrent.com:6881",
        "router.utorrent.com:6881",
        "dht.transmissionbt.com:6881",
    ]
    .iter()
    .filter_map(|s| s.to_socket_addrs().ok()?.find(SocketAddr::is_ipv4))
    .collect();
    let Ok(peers) = crate::dht::discover(meta.info_hash, id, &bootstrap) else {
        return 0;
    };
    write_addresses(&peers, out, capacity)
}

#[no_mangle]
unsafe extern "C" fn bear_next_peer(
    download: *mut Download,
    addresses: *const BearAddress,
    count: usize,
    peer_id: *const u8,
) -> i32 {
    let Some(download) = download.as_mut() else {
        return INVALID;
    };
    if peer_id.is_null() || count > 40 || (count > 0 && addresses.is_null()) {
        return INVALID;
    }
    let id = slice::from_raw_parts(peer_id, 20).try_into().unwrap();
    let mut peers = Vec::with_capacity(count);
    for index in 0..count {
        let text = &(*addresses.add(index)).text;
        let bytes = slice::from_raw_parts(text.as_ptr().cast::<u8>(), text.len());
        let Ok(address) = CStr::from_bytes_until_nul(bytes) else {
            return INVALID;
        };
        let Some(peer) = address.to_str().ok().and_then(|s| s.parse().ok()) else {
            return INVALID;
        };
        peers.push(peer);
    }
    match download.next_peer(&peers, id) {
        Ok(()) => OK,
        Err(e) if e.kind() == io::ErrorKind::Interrupted => CANCELLED,
        Err(e) if e.kind() == io::ErrorKind::NotConnected => NEED_PEER,
        Err(_) => NETWORK,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_torrents_never_contact_dht() {
        let mut data = b"d4:infod6:lengthi1e4:name1:x12:piece lengthi1e6:pieces20:".to_vec();
        data.extend_from_slice(&[0; 20]);
        data.extend_from_slice(b"7:privatei1eee");
        let meta = meta::parse(&data).unwrap();
        assert!(meta.private);
        let mut address = BearAddress { text: [0; 22] };
        assert_eq!(
            unsafe { bear_dht(&meta, [1; 20].as_ptr(), &mut address, 1) },
            0
        );
    }
}
