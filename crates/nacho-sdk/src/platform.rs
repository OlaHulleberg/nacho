use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(unix)]
pub fn random_fill(buf: &mut [u8]) {
    use std::io::Read;
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(buf))
        .is_err()
    {
        std::process::abort();
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
pub fn random_fill(buf: &mut [u8]) {
    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptGenRandom(handle: usize, buf: *mut u8, len: u32, flags: u32) -> i32;
    }
    for chunk in buf.chunks_mut(u32::MAX as usize) {
        if unsafe { BCryptGenRandom(0, chunk.as_mut_ptr(), chunk.len() as u32, 2) } != 0 {
            std::process::abort();
        }
    }
}

#[cfg(target_os = "wasi")]
#[allow(unsafe_code)]
pub fn random_fill(buf: &mut [u8]) {
    #[link(wasm_import_module = "wasi:random/random@0.2.0")]
    unsafe extern "C" {
        #[link_name = "get-random-u64"]
        fn random_u64() -> u64;
    }
    for chunk in buf.chunks_mut(8) {
        chunk.copy_from_slice(&unsafe { random_u64() }.to_le_bytes()[..chunk.len()]);
    }
}
