//! Prepare a private, versioned FFmpeg copy without blocking startup or touching PATH.
use anyhow::{Context, Result, ensure};
use finch_screen::hw_encoder::{detected_encoders, prepare_encoder};
use ring::digest::{Context as Digest, SHA256};
use std::{
    fs::{self, File},
    io::{Read, Write},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

const URL: &str = "https://github.com/GyanD/codexffmpeg/releases/download/9.0.2/ffmpeg-9.0.2-essentials_build.zip";
const ZIP_SIZE: u64 = 114_768_076;
const ZIP_HASH: &str = "60f467265b1e312373dbcd92200c2618a74850f98d3d078e94296bb3fa2047ba";
const EXE_HASH: &str = "3256173f3f8bffd7df12227c68adf68025edb1832273a9530688a7bb1ed8edec";

fn valid(path: &Path, expected: &str) -> Result<bool> {
    use std::fmt::Write;
    let mut file = File::open(path)?;
    let mut hash = Digest::new(&SHA256);
    let mut buf = [0; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    let mut hex = String::with_capacity(64);
    for byte in hash.finish().as_ref() {
        write!(hex, "{byte:02x}")?;
    }
    Ok(hex == expected)
}

struct Stage(PathBuf);
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

async fn managed(root: &Path) -> Result<PathBuf> {
    let dir = root.join("encoder").join("9.0.2");
    let exe = dir.join("ffmpeg.exe");
    if valid(&exe, EXE_HASH).unwrap_or(false) {
        return Ok(exe);
    }
    fs::create_dir_all(&dir)?;
    let stage = dir.join(uuid::Uuid::new_v4().to_string());
    fs::create_dir(&stage)?;
    let stage = Stage(stage);
    let archive = stage.0.join("package.zip");
    let mut file = File::create_new(&archive)?;
    let mut response = reqwest::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(300))
        .user_agent("FinchSpeak encoder setup")
        .build()?
        .get(URL)
        .send()
        .await
        .map_err(|e| e.without_url())?
        .error_for_status()
        .map_err(|e| e.without_url())?;
    let mut received = 0;
    while let Some(chunk) = response.chunk().await.map_err(|e| e.without_url())? {
        received += chunk.len() as u64;
        ensure!(received <= ZIP_SIZE, "oversized FFmpeg archive");
        file.write_all(&chunk)?;
    }
    drop(file);
    ensure!(
        received == ZIP_SIZE && valid(&archive, ZIP_HASH)?,
        "unexpected FFmpeg archive"
    );
    let mut sys = [0u16; 512];
    let len = unsafe {
        windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW(
            sys.as_mut_ptr(),
            sys.len() as u32,
        )
    } as usize;
    ensure!(
        len > 0 && len < sys.len(),
        "missing Windows system directory"
    );
    let tar = PathBuf::from(String::from_utf16(&sys[..len])?).join("tar.exe");
    let new = stage.0.join("ffmpeg.exe");
    let status = Command::new(tar)
        .creation_flags(0x08000000)
        .args(["-xOf"])
        .arg(&archive)
        .arg("ffmpeg-9.0.2-essentials_build/bin/ffmpeg.exe")
        .stdin(Stdio::null())
        .stdout(File::create_new(&new)?)
        .stderr(Stdio::null())
        .status()?;
    ensure!(
        status.success() && valid(&new, EXE_HASH)?,
        "invalid FFmpeg binary"
    );
    fs::rename(new, &exe).context("installing verified FFmpeg")?;
    Ok(exe)
}

fn setup(cache: &Path) -> Result<()> {
    let names = detected_encoders();
    if names.is_empty() {
        tracing::info!("Screen sharing: OpenH264 (no matching hardware)");
        return Ok(());
    }
    let path = if let Some(manual) = std::env::var_os("FINCH_FFMPEG") {
        PathBuf::from(manual)
    } else {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(managed(cache))?
    };
    let selected = prepare_encoder(path, &names).unwrap_or("OpenH264");
    tracing::info!(selected, "Screen encoder ready");
    Ok(())
}

pub fn start(cache: PathBuf) {
    if let Err(e) = std::thread::Builder::new()
        .name("finch-encoder-setup".into())
        .spawn(move || {
            if let Err(e) = setup(&cache) {
                tracing::warn!("Screen sharing will use OpenH264: {e}");
            }
        })
    {
        tracing::warn!("Cannot prepare screen encoder: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_untrusted_cached_binary() {
        let path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::write(&path, b"abc").unwrap();
        assert!(!valid(&path, EXE_HASH).unwrap());
        assert!(
            valid(
                &path,
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
            )
            .unwrap()
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    #[ignore = "requires internet and a supported hardware encoder"]
    fn clean_cache_and_real_gpu() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&root).unwrap();
        let stage = Stage(root);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let path = rt.block_on(managed(&stage.0)).unwrap();
        let modified = path.metadata().unwrap().modified().unwrap();
        assert_eq!(
            rt.block_on(managed(&stage.0))
                .unwrap()
                .metadata()
                .unwrap()
                .modified()
                .unwrap(),
            modified
        );
        let names = detected_encoders();
        let selected =
            prepare_encoder(path, &names).expect("no encoder passed the real frame test");
        println!("adapters {names:?}, using {selected}");
    }
}
