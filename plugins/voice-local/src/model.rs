use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use directories::BaseDirs;
use nacho_contracts::voice::VoicePhase;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use tokio::sync::watch;

const NAME: &str = "ggml-base-q5_1.bin";
const URL: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base-q5_1.bin";
const HASH: &str = "422f1ae452ade6f30a004d7e5c6a43195e4433bc370bf23fac9cc591f01a8898";
const SIZE: u64 = 59_707_625;

fn path() -> Result<PathBuf, String> {
    let base = BaseDirs::new().ok_or("Could not locate your cache directory.")?;
    Ok(base.cache_dir().join("nacho").join("voice").join(NAME))
}

pub fn installed() -> bool {
    path().is_ok_and(|p| p.metadata().is_ok_and(|m| m.len() == SIZE))
}

fn verified(path: &Path) -> bool {
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    if !file.metadata().is_ok_and(|m| m.len() == SIZE) {
        return false;
    }
    let mut hash = Sha256::new();
    let mut input = file.take(SIZE + 1);
    let mut buffer = vec![0; 128 * 1024];
    loop {
        match input.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => hash.update(&buffer[..n]),
            Err(_) => return false,
        }
    }
    let mut digest = String::with_capacity(64);
    for byte in hash.finalize() {
        use std::fmt::Write as _;
        let _ = write!(&mut digest, "{byte:02x}");
    }
    digest == HASH
}

pub async fn prepare(tx: &watch::Sender<VoicePhase>) -> Result<PathBuf, String> {
    let path = path()?;
    let cached = path.clone();
    if tokio::task::spawn_blocking(move || verified(&cached))
        .await
        .unwrap_or(false)
    {
        return Ok(path);
    }
    tx.send_replace(VoicePhase::Downloading { percent: 0 });
    let parent = path.parent().ok_or("Missing cache directory.")?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let mut file = NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    download(&mut file, tx).await?;
    tx.send_replace(VoicePhase::Verifying);
    tokio::task::spawn_blocking(move || {
        if !verified(file.path()) {
            return Err("Speech model verification failed.".to_owned());
        }
        file.persist(&path).map_err(|e| e.to_string())?;
        Ok(path)
    })
    .await
    .map_err(|e| e.to_string())?
}

async fn download(file: &mut NamedTempFile, tx: &watch::Sender<VoicePhase>) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|e| e.to_string())?;
    let mut response = client
        .get(URL)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| "Model download failed. Check your connection and retry.")?;
    let mut received = 0;
    while let Some(bytes) = response
        .chunk()
        .await
        .map_err(|_| "Model download interrupted.")?
    {
        received += bytes.len() as u64;
        if received > SIZE {
            return Err("Unexpected speech model size.".to_owned());
        }
        file.write_all(&bytes).map_err(|e| e.to_string())?;
        let percent = (received * 100 / SIZE) as u8;
        tx.send_replace(VoicePhase::Downloading { percent });
    }
    if received != SIZE {
        return Err("Incomplete speech model download.".to_owned());
    }
    Ok(())
}

#[test]
fn incomplete_cache_is_not_used() -> Result<(), std::io::Error> {
    let mut file = NamedTempFile::new()?;
    file.write_all(b"partial download")?;
    assert!(!verified(file.path()));
    Ok(())
}
