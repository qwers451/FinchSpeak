//! Low-latency FFmpeg bridge. Probe actual hardware before starting a share.
use super::{
    EncodeOutcome, EncodedFrame, FrameEncoder, H264EncoderError, H264VideoEncoder,
    VideoEncoderConfig,
};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::Duration;

type Selection = (PathBuf, &'static str);
static SELECTED: std::sync::OnceLock<Option<Selection>> = std::sync::OnceLock::new();

fn candidates(vendors: &[u32], preference: Option<&str>) -> Vec<&'static str> {
    [
        (0x10de, "nvenc", "h264_nvenc"),
        (0x1002, "amf", "h264_amf"),
        (0x8086, "qsv", "h264_qsv"),
    ]
    .into_iter()
    .filter(|(id, short, _)| match preference {
        Some("auto") | None => vendors.contains(id),
        Some(value) => value == *short,
    })
    .map(|(_, _, name)| name)
    .collect()
}

#[cfg(windows)]
pub fn detected_encoders() -> Vec<&'static str> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1,
    };
    let mut vendors = Vec::new();
    // Enumerate all hardware adapters, including GPUs without a connected display.
    unsafe {
        if let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() {
            for i in 0.. {
                let Ok(adapter) = factory.EnumAdapters1(i) else {
                    break;
                };
                if let Ok(desc) = adapter.GetDesc1()
                    && desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0
                {
                    vendors.push(desc.VendorId);
                }
            }
        }
    }
    candidates(
        &vendors,
        std::env::var("FINCH_H264_ENCODER").ok().as_deref(),
    )
}

fn select(
    names: &[&'static str],
    mut probe: impl FnMut(&'static str) -> bool,
) -> Option<&'static str> {
    names.iter().copied().find(|name| probe(name))
}

fn probe_codec(path: &Path, codec: &str) -> bool {
    let config = VideoEncoderConfig {
        width: 640,
        height: 360,
        fps: 30,
        bitrate_bps: 1_000_000,
    };
    let Ok(worker) = Worker::start(path, codec, config) else {
        return false;
    };
    let Ok(mut decoder) = openh264::decoder::Decoder::new() else {
        return false;
    };
    for color in [32, 96] {
        if worker.input.try_send(vec![color; 640 * 360 * 4].into()).is_err() {
            return false;
        }
        let Ok(packet) = worker.output.recv_timeout(Duration::from_secs(3)) else {
            return false;
        };
        if !matches!(decoder.decode(&packet), Ok(Some(_))) {
            return false;
        }
    }
    true
}

/// Call off the UI and media threads, after verification of the managed FFmpeg file.
pub fn prepare_encoder(path: PathBuf, names: &[&'static str]) -> Option<&'static str> {
    SELECTED
        .get_or_init(|| {
            if !path.is_absolute() || !path.is_file() {
                return None;
            }
            select(names, |name| probe_codec(&path, name)).map(|name| (path, name))
        })
        .as_ref()
        .map(|(_, name)| *name)
}

/// The automatic setup publishes a working encoder only once per process.
pub fn hardware_ready() -> bool {
    SELECTED.get().is_some_and(Option::is_some)
}

fn configured_encoder() -> Option<Selection> {
    if let Some(selected) = SELECTED.get() {
        return selected.clone();
    }
    // Standalone clients and existing manual setups still accept an explicit path.
    let path = PathBuf::from(std::env::var_os("FINCH_FFMPEG")?);
    if !path.is_absolute() || !path.is_file() {
        return None;
    }
    let pref = std::env::var("FINCH_H264_ENCODER").ok();
    let codec = candidates(&[0x10de], pref.as_deref()).first().copied()?;
    Some((path, codec))
}

pub fn preferred_encoder(
    config: VideoEncoderConfig,
) -> Result<Box<dyn FrameEncoder>, H264EncoderError> {
    let software = H264VideoEncoder::with_config(config)?;
    let Some((path, codec)) = configured_encoder() else {
        return Ok(Box::new(software));
    };
    Ok(Box::new(Accelerated {
        path,
        codec,
        software,
        worker: None,
        failed: false,
        id: 0,
    }))
}

pub(super) fn keyframe(data: &[u8]) -> Option<bool> {
    data.windows(4).find_map(|header| {
        if header[..3] != [0, 0, 1] {
            return None;
        }
        match header[3] & 31 {
            5 => Some(true),
            1 => Some(false),
            _ => None,
        }
    })
}

fn gop(fps: u8) -> u8 {
    fps.clamp(4, 60).div_ceil(4).min(10)
}

struct Worker {
    child: Child,
    input: SyncSender<bytes::Bytes>,
    output: Receiver<Vec<u8>>,
    until_idr: u8,
    require_idr: bool,
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Worker {
    fn start(path: &Path, codec: &str, config: VideoEncoderConfig) -> std::io::Result<Self> {
        let mut cmd = Command::new(path);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let size = format!("{}x{}", config.width, config.height);
        let fps = config.fps.max(1).to_string();
        let rate = config.bitrate_bps.to_string();
        // A second of VBV credit lets a single IDR monopolize the relay and
        // decoder. Allow three frame budgets, even at the lowest preset.
        let buffer = config.bitrate_bps.div_ceil(u32::from(config.fps.max(3)) / 3).to_string();
        cmd.args([
            "-nostdin",
            "-loglevel",
            "quiet",
            "-f",
            "rawvideo",
            "-pixel_format",
            "bgra",
            "-video_size",
            &size,
            "-framerate",
            &fps,
            "-probesize",
            "32",
            "-analyzeduration",
            "1",
            "-i",
            "pipe:0",
            "-map",
            "0:v",
            "-pix_fmt",
            "nv12",
            "-c:v",
            codec,
            "-bf",
            "0",
            "-b:v",
            &rate,
            "-maxrate",
            &rate,
            "-bufsize",
            &buffer,
            // Bound recovery after an unrecoverable delta to ten frames at
            // 60 Hz, retaining the existing cadence at 30 Hz and below.
            "-g",
            &gop(config.fps).to_string(),
        ]);
        match codec {
            "h264_nvenc" => cmd.args([
                "-rc",
                "cbr",
                "-preset",
                "p2",
                "-tune",
                "ull",
                "-zerolatency",
                "1",
                "-delay",
                "0",
            ]),
            "h264_qsv" => cmd.args([
                "-preset",
                "veryfast",
                "-async_depth",
                "1",
                "-look_ahead",
                "0",
            ]),
            _ => cmd.args(["-usage", "ultralowlatency", "-quality", "speed"]),
        };
        // framecrc reports one packet length before the matching Annex B bytes are written.
        let mut child = cmd
            .args([
                "-f",
                "tee",
                "[f=framecrc:flush_packets=1]pipe:2|[f=h264:flush_packets=1]pipe:1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
        let (input, frames) = mpsc::sync_channel::<bytes::Bytes>(1);
        let (packets, output) = mpsc::sync_channel(1);
        let worker = Self {
            child,
            input,
            output,
            until_idr: 0,
            require_idr: true,
        };
        std::thread::Builder::new()
            .name("finch-h264".into())
            .spawn(move || {
                while let Ok(frame) = frames.recv() {
                    if stdin.write_all(&frame).is_err() {
                        break;
                    }
                    let Some(len) = lines
                        .by_ref()
                        .map_while(Result::ok)
                        .find(|s| !s.starts_with('#'))
                        .and_then(|line| line.split(',').nth(4)?.trim().parse::<usize>().ok())
                        .filter(|&n| n > 0 && n <= finch_protocol::media::MAX_KEYFRAME_BYTES)
                    else {
                        break;
                    };
                    let mut packet = vec![0; len];
                    if stdout.read_exact(&mut packet).is_err() || packets.send(packet).is_err() {
                        break;
                    }
                }
            })?;
        Ok(worker)
    }
}

struct Accelerated {
    path: PathBuf,
    codec: &'static str,
    software: H264VideoEncoder,
    worker: Option<Worker>,
    failed: bool,
    id: u16,
}

impl Accelerated {
    fn packet(&mut self, pixels: bytes::Bytes) -> Option<EncodedFrame> {
        let first = self.worker.is_none();
        if first {
            self.worker =
                Some(Worker::start(&self.path, self.codec, *self.software.config()).ok()?);
        }
        let worker = self.worker.as_mut()?;
        worker.input.try_send(pixels).ok()?;
        let timeout = Duration::from_millis(if first { 1500 } else { 350 });
        let data = worker.output.recv_timeout(timeout).ok()?;
        let is_keyframe = keyframe(&data)?;
        if worker.require_idr && !is_keyframe {
            return None;
        }
        worker.require_idr = false;
        worker.until_idr = if is_keyframe {
            gop(self.software.config().fps) - 1
        } else {
            worker.until_idr.saturating_sub(1)
        };
        Some(EncodedFrame {
            is_keyframe,
            data: data.into(),
            frame_id: self.id,
        })
    }
}

impl FrameEncoder for Accelerated {
    fn prepare_rollback(mut self: Box<Self>) -> Option<Receiver<Box<dyn FrameEncoder>>> {
        let remaining = self.worker.as_ref()?.until_idr;
        let (tx, rx) = mpsc::sync_channel(1);
        // Reuse the session we already own. Finish just its partial GOP off
        // the send thread so a rollback never references discarded frames.
        std::thread::Builder::new().name("screen-rollback".into()).spawn(move || {
            if remaining > 0 {
                let blank = bytes::Bytes::from(vec![0; self.width() as usize * self.height() as usize * 4]);
                for _ in 0..remaining {
                    if self.packet(blank.clone()).is_none() { return; }
                }
            }
            if let Some(worker) = self.worker.as_mut() {
                worker.require_idr = true;
                let _ = tx.send(self as Box<dyn FrameEncoder>);
            }
        }).ok()?;
        Some(rx)
    }

    fn prepare_upgrade(&self, config: VideoEncoderConfig) -> Option<Receiver<Box<dyn FrameEncoder>>> {
        if self.failed || self.worker.is_none() { return None; }
        let (tx, rx) = mpsc::sync_channel(1);
        let path = self.path.clone();
        let codec = self.codec;
        // Keep the current encoder until the other GPU session has actually
        // initialized. A driver limiting concurrent sessions can refuse this.
        let _ = std::thread::Builder::new().name("screen-upgrade".into()).spawn(move || {
            let Ok(software) = H264VideoEncoder::with_config(config) else { return };
            let mut candidate = Accelerated { path, codec, software, worker: None, failed: false, id: 0 };
            // Consume exactly one GOP off the wire. No desktop pixels enter
            // this thread. The caller checks the first real frame for an IDR.
            let blank = bytes::Bytes::from(vec![0; config.width as usize * config.height as usize * 4]);
            for _ in 0..gop(config.fps) {
                if candidate.packet(blank.clone()).is_none() { return; }
            }
            let _ = tx.send(Box::new(candidate) as Box<dyn FrameEncoder>);
        });
        Some(rx)
    }

    fn width(&self) -> u32 {
        self.software.width()
    }
    fn height(&self) -> u32 {
        self.software.height()
    }
    fn force_keyframe(&mut self) {
        self.worker = None;
        self.software.force_keyframe();
    }
    fn request_refresh(&mut self) {
        if self.failed {
            self.software.force_keyframe();
        }
    }
    fn encode_bgra(&mut self, pixels: &[u8]) -> Result<EncodeOutcome, H264EncoderError> {
        self.encode_shared_bgra(bytes::Bytes::copy_from_slice(pixels))
    }
    fn encode_shared_bgra(&mut self, pixels: bytes::Bytes) -> Result<EncodeOutcome, H264EncoderError> {
        let expected = (self.width() * self.height() * 4) as usize;
        if pixels.len() != expected {
            return Err(H264EncoderError::InvalidBufferSize {
                expected,
                actual: pixels.len(),
                width: self.width(),
                height: self.height(),
            });
        }
        if !self.failed {
            if let Some(frame) = self.packet(pixels.clone()) {
                self.id = self.id.wrapping_add(1);
                return Ok(EncodeOutcome::Frame(frame));
            }
            tracing::warn!(
                codec = self.codec,
                "Hardware encoder unavailable, falling back to OpenH264"
            );
            self.worker = None;
            self.failed = true;
        }
        let mut outcome = self.software.encode_bgra(&pixels)?;
        if let EncodeOutcome::Frame(frame) = &mut outcome {
            frame.frame_id = self.id;
            self.id = self.id.wrapping_add(1);
        }
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires FINCH_FFMPEG and an NVIDIA adapter"]
    fn nvenc_motion_has_bounded_keyframe_bursts() {
        let config = VideoEncoderConfig {
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate_bps: 8_000_000,
        };
        let path = PathBuf::from(std::env::var_os("FINCH_FFMPEG").unwrap());
        let worker = Worker::start(&path, "h264_nvenc", config).unwrap();
        let mut sizes = vec![];
        for frame in 0..46u32 {
            let mut pixels = Vec::with_capacity(1920 * 1080 * 4);
            let mut seed = frame;
            for y in 0..1080u32 {
                for x in 0..1920u32 {
                    let cell = ((x + frame * 6) / 8).wrapping_mul(2654435761)
                        ^ ((y + frame * 4) / 16).wrapping_mul(40503);
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    let v = (cell % 140) as u8 + (seed >> 27) as u8;
                    pixels.extend_from_slice(&[v, v, v, 255]);
                }
            }
            worker.input.send(pixels.into()).unwrap();
            let packet = worker.output.recv_timeout(Duration::from_secs(2)).unwrap();
            if keyframe(&packet) == Some(true) {
                assert!(frame <= sizes.len() as u32 * 10, "late recovery IDR at frame {frame}");
                sizes.push(packet.len());
            }
        }
        assert!(sizes.len() >= 5 && sizes.iter().all(|&size| size < 100_000), "{sizes:?}");
    }

    #[test]
    #[ignore = "requires FINCH_FFMPEG and an NVIDIA adapter"]
    fn nvenc_replacement_starts_with_a_live_idr_while_the_old_worker_runs() {
        let config = VideoEncoderConfig { width: 1280, height: 720, fps: 60, bitrate_bps: 1_000_000 };
        let mut active = preferred_encoder(config).unwrap();
        let bgra = bytes::Bytes::from(vec![100; 1280 * 720 * 4]);
        active.encode_shared_bgra(bgra.clone()).unwrap();
        let ready = active.prepare_upgrade(VideoEncoderConfig { bitrate_bps: 1_250_000, ..config }).unwrap();
        active.encode_shared_bgra(bgra.clone()).unwrap();
        let mut next = ready.recv_timeout(Duration::from_secs(5)).unwrap();
        let output = next.encode_shared_bgra(bgra.clone()).unwrap();
        assert!(matches!(output, EncodeOutcome::Frame(frame) if frame.is_keyframe));
        let back = active.prepare_rollback().unwrap();
        let mut previous = back.recv_timeout(Duration::from_secs(2)).unwrap();
        let output = previous.encode_shared_bgra(bgra).unwrap();
        assert!(matches!(output, EncodeOutcome::Frame(frame) if frame.is_keyframe));
    }

    #[test]
    fn auto_encoder_hybrid_and_fallback() {
        let ids = [0x8086, 0x10de, 0x1002, 0x10de, 0x1414];
        let codecs = candidates(&ids, None);
        assert_eq!(codecs, ["h264_nvenc", "h264_amf", "h264_qsv"]);
        let mut probes = vec![];
        assert_eq!(
            select(&codecs, |codec| {
                probes.push(codec);
                codec == "h264_amf"
            }),
            Some("h264_amf")
        );
        assert_eq!(probes, ["h264_nvenc", "h264_amf"]);
        assert_eq!(select(&codecs, |_| false), None);
        assert!(candidates(&[], None).is_empty());
        assert_eq!(candidates(&[0x8086], None), ["h264_qsv"]);
        assert_eq!(candidates(&[0x1002], None), ["h264_amf"]);
        assert_eq!(candidates(&ids, Some("qsv")), ["h264_qsv"]);
        assert!(candidates(&ids, Some("off")).is_empty());
    }
    #[test]
    #[ignore = "requires FINCH_FFMPEG and an NVIDIA adapter"]
    fn nvenc_smoke() {
        let path = PathBuf::from(std::env::var_os("FINCH_FFMPEG").unwrap());
        let config = VideoEncoderConfig {
            width: 1280,
            height: 720,
            fps: 30,
            bitrate_bps: 3_000_000,
        };
        let worker = Worker::start(&path, "h264_nvenc", config).unwrap();
        let mut decoder = openh264::decoder::Decoder::new().unwrap();
        for index in 0..30 {
            worker.input.send(vec![index; 1280 * 720 * 4].into()).unwrap();
            let packet = worker.output.recv_timeout(Duration::from_secs(2)).unwrap();
            if index % 8 == 0 {
                assert_eq!(
                    keyframe(&packet),
                    Some(true),
                    "missing periodic IDR at {index}"
                );
                decoder = openh264::decoder::Decoder::new().unwrap();
            }
            assert!(decoder.decode(&packet).unwrap().is_some());
        }
    }
}
