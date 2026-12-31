// The C contract in bear_engine.h requires valid, exclusively owned handles.
use crate::{
    download::{Download, Progress},
    meta::{self, Meta},
};
use std::{
    ffi::{c_char, CStr, CString},
    io,
    path::Path,
    ptr, slice,
};

const OK: i32 = 0;
const INVALID: i32 = 1;
const IO: i32 = 2;
const NEED_PEER: i32 = 3;
const UNAVAILABLE: i32 = 4;
const NETWORK: i32 = 5;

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
    for (index, peer) in peers.iter().take(capacity).enumerate() {
        let mut address = BearAddress { text: [0; 22] };
        for (dst, byte) in address.text.iter_mut().zip(peer.to_string().bytes()) {
            *dst = byte as c_char;
        }
        out.add(index).write(address);
    }
    peers.len().min(capacity)
}
