use super::{history_path, sidecar, write_private};
use std::{
    ffi::{c_char, CString},
    fs,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::Duration,
};

const HEADER: &[u8] = b"\xffTabT1";
const LIMIT: usize = 512 * 1024;

extern "C" {
    fn tabt_history_open(layout: *const c_char, create: bool) -> bool;
    fn tabt_history_transform(
        encrypt: bool,
        input: *const u8,
        len: usize,
        output: *mut u8,
        capacity: usize,
    ) -> usize;
}

pub(super) fn open() -> bool {
    let Some(path) = sidecar("history") else {
        return false;
    };
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let Ok(name) = CString::new(name) else {
        return false;
    };
    if unsafe { tabt_history_open(name.as_ptr(), false) } {
        return true;
    }
    // Never replace a lost key and silently overwrite its existing archives.
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().is_some_and(|ext| ext == "txt")
                && read(&p).is_ok_and(|data| data.starts_with(HEADER))
            {
                return false;
            }
        }
    }
    unsafe { tabt_history_open(name.as_ptr(), true) }
}

fn transform(encrypt: bool, input: &[u8]) -> io::Result<Vec<u8>> {
    let mut output = vec![0; input.len() + 256];
    let n = unsafe {
        tabt_history_transform(
            encrypt,
            input.as_ptr(),
            input.len(),
            output.as_mut_ptr(),
            output.len(),
        )
    };
    if n == 0 || n > output.len() {
        return Err(io::Error::other(
            "Cannot access encrypted terminal history.",
        ));
    }
    output.truncate(n);
    Ok(output)
}

pub(super) fn save(path: &Path, text: &str) -> io::Result<()> {
    let mut plaintext = vec![1];
    plaintext.extend_from_slice(text.as_bytes());
    let data = transform(true, &plaintext)?;
    write_private(path, &[HEADER, &data].concat())
}

fn read(path: &Path) -> io::Result<Vec<u8>> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::new();
    file.take((LIMIT + 513) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > LIMIT + 512 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

pub(super) fn archived(key: u128) -> String {
    let Some(path) = history_path(key) else {
        return String::new();
    };
    let Ok(data) = read(&path) else {
        return String::new();
    };
    let Some(body) = data.strip_prefix(HEADER) else {
        return String::new();
    };
    let Ok(plain) = transform(false, body) else {
        return String::new();
    };
    plain
        .strip_prefix(&[1])
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .unwrap_or_default()
        .to_owned()
}

// Only manage numeric archive files owned by this layout. Replace legacy
// plaintext atomically and leave the original intact if encryption fails.
pub(super) fn maintain(enabled: bool, live: &[u128]) -> io::Result<()> {
    let Some(dir) = sidecar("history") else {
        return Ok(());
    };
    let meta = match fs::symlink_metadata(&dir) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if !meta.is_dir() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut failure = None;
    for entry in fs::read_dir(dir)? {
        let result = entry.and_then(|e| {
            let path = e.path();
            let Some(id) = path
                .file_stem()
                .and_then(|s| s.to_str()?.parse::<u128>().ok())
            else {
                return Ok(());
            };
            if path.extension().is_none_or(|ext| ext != "txt") || !e.file_type()?.is_file() {
                return Ok(());
            }
            let expired = e
                .metadata()?
                .modified()?
                .elapsed()
                .is_ok_and(|age| age > Duration::from_secs(30 * 86400));
            if !enabled {
                return fs::remove_file(path);
            }
            let bytes = read(&path)?;
            if bytes.starts_with(HEADER) && (expired || !live.contains(&id)) {
                return fs::remove_file(path);
            }
            if !bytes.starts_with(HEADER) {
                let text = std::str::from_utf8(&bytes).map_err(|_| io::ErrorKind::InvalidData)?;
                save(&path, &super::tail(text))?;
            }
            Ok(())
        });
        if let Err(e) = result {
            failure = Some(e);
        }
    }
    failure.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    #[test]
    fn encrypted_history_round_trips_and_detects_changes() {
        extern "C" {
            fn tabt_history_self_test() -> bool;
        }
        assert!(unsafe { tabt_history_self_test() });
    }
}
