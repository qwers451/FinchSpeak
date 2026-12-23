//! Low-latency FFmpeg bridge. Probe actual hardware before starting a share.
use super::{
    EncodeOutcome, EncodedFrame, FrameEncoder, H264EncoderError, H264VideoEncoder,
    VideoEncoderConfig,
};
use crate::yuv::bgra_to_nv12;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::Duration;

/// How a codec provides key frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Keys {
    /// Exactly where this side asks for them, without restarting the process.
    OnDemand,
    /// Only every [`gop`] frames; an earlier one needs a new process.
    Periodic,
}

type Selection = (PathBuf, &'static str, Keys);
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

/// Frames of the probe at which a key frame is requested.
const PROBE_KEY: usize = 3;

/// Whether `codec` encodes on this machine and, if so, how it provides key frames. A driver or
/// FFmpeg build that ignores the request falls back to a short fixed interval.
fn probe_codec(path: &Path, codec: &str) -> Option<Keys> {
    [Keys::OnDemand, Keys::Periodic].into_iter().find(|&keys| probe_mode(path, codec, keys).is_some())
}

fn probe_mode(path: &Path, codec: &str, keys: Keys) -> Option<()> {
    let config = VideoEncoderConfig {
        width: 640,
        height: 360,
        fps: 30,
        bitrate_bps: 1_000_000,
    };
    let worker = Worker::start(path, codec, config, keys).ok()?;
    let mut decoder = openh264::decoder::Decoder::new().ok()?;
    let frames = if keys == Keys::OnDemand { PROBE_KEY + 2 } else { 2 };
    for index in 0..frames {
        let picture = vec![32 + index as u8 * 24; 640 * 360 * 3 / 2];
        worker.input.try_send((picture, index == PROBE_KEY)).ok()?;
        let packet = worker.output.recv_timeout(Duration::from_secs(3)).ok()?;
        if !matches!(decoder.decode(&packet), Ok(Some(_))) {
            return None;
        }
        if keys == Keys::OnDemand && keyframe(&packet) != Some(index == 0 || index == PROBE_KEY) {
            return None;
        }
    }
    Some(())
}

/// Call off the UI and media threads, after verification of the managed FFmpeg file.
pub fn prepare_encoder(path: PathBuf, names: &[&'static str]) -> Option<&'static str> {
    SELECTED
        .get_or_init(|| {
            if !path.is_absolute() || !path.is_file() {
                return None;
            }
            let mut keys = Keys::Periodic;
            let codec = select(names, |name| probe_codec(&path, name).map(|mode| keys = mode).is_some())?;
            tracing::info!(codec, ?keys, "Hardware encoder probed");
            Some((path, codec, keys))
        })
        .as_ref()
        .map(|(_, name, _)| *name)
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
    static MANUAL: std::sync::OnceLock<Keys> = std::sync::OnceLock::new();
    let keys = *MANUAL.get_or_init(|| probe_codec(&path, codec).unwrap_or(Keys::Periodic));
    Some((path, codec, keys))
}

pub fn preferred_encoder(
    config: VideoEncoderConfig,
) -> Result<Box<dyn FrameEncoder>, H264EncoderError> {
    let software = H264VideoEncoder::with_config(config)?;
    let Some((path, codec, keys)) = configured_encoder() else {
        return Ok(Box::new(software));
    };
    Ok(Box::new(Accelerated::new(path, codec, keys, software)))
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

/// Longest interval between key frames on demand, in seconds of video. Each one costs several
/// ordinary frames, so on a clean link detail grows with this interval.
const CALM_KEY_SECONDS: u32 = 2;

/// Frames until the next key frame when they come on demand. A lossy link keeps the short
/// interval, which repairs the picture without waiting for a round trip; it widens again once
/// nobody has asked for a refresh for a while.
fn key_interval(fps: u8, since_refresh: Option<u32>) -> u32 {
    let rate = u32::from(fps.max(1));
    match since_refresh {
        Some(frames) if frames < 5 * rate => u32::from(gop(fps)),
        Some(frames) if frames < 20 * rate => rate.div_ceil(2),
        _ => CALM_KEY_SECONDS * rate,
    }
}

/// A raw Matroska stream carries a time stamp per picture. FFmpeg turns the ones marked here into
/// key frames; there is no other way to ask a running process for one.
mod marked {
    /// The marked picture is this many microseconds late; ordinary ones are multiples of ten.
    const MARK: u64 = 5;
    /// `-force_key_frames` for that mark. Rounding the double leaves at most one unit of error.
    pub const FORCE: &str = "expr:gte(mod(round(t*1000000),10),4)";

    fn element(out: &mut Vec<u8>, id: &[u8], body: &[u8]) {
        size(out, id, body.len());
        out.extend_from_slice(body);
    }

    fn size(out: &mut Vec<u8>, id: &[u8], len: usize) {
        out.extend_from_slice(id);
        // Eight byte form: 1 << 56 marks the length of the length.
        out.extend_from_slice(&(len as u64 | 1 << 56).to_be_bytes());
    }

    fn number(out: &mut Vec<u8>, id: &[u8], value: u64) {
        element(out, id, &value.to_be_bytes());
    }

    /// The part before the first picture: one NV12 track of unknown duration, in microseconds.
    pub fn header(width: u32, height: u32, fps: u8) -> Vec<u8> {
        let (mut ebml, mut info, mut video, mut track, mut tracks) = (vec![], vec![], vec![], vec![], vec![]);
        element(&mut ebml, &[0x42, 0x82], b"matroska");
        number(&mut ebml, &[0x42, 0x87], 4);
        number(&mut ebml, &[0x42, 0x85], 2);
        number(&mut info, &[0x2a, 0xd7, 0xb1], 1_000);
        element(&mut info, &[0x4d, 0x80], b"finch");
        element(&mut info, &[0x57, 0x41], b"finch");
        number(&mut video, &[0xb0], width.into());
        number(&mut video, &[0xba], height.into());
        element(&mut video, &[0x2e, 0xb5, 0x24], b"NV12");
        for id in [&[0xd7][..], &[0x73, 0xc5], &[0x83]] { number(&mut track, id, 1); }
        number(&mut track, &[0x23, 0xe3, 0x83], 1_000_000_000 / u64::from(fps.max(1)));
        element(&mut track, &[0x86], b"V_UNCOMPRESSED");
        element(&mut track, &[0xe0], &video);
        element(&mut tracks, &[0xae], &track);
        let mut out = vec![];
        element(&mut out, &[0x1a, 0x45, 0xdf, 0xa3], &ebml);
        out.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]);
        element(&mut out, &[0x15, 0x49, 0xa9, 0x66], &info);
        element(&mut out, &[0x16, 0x54, 0xae, 0x6b], &tracks);
        out
    }

    /// What precedes the `len` bytes of picture `index`. The first one is a key frame anyway and
    /// must not be marked: FFmpeg counts time from it.
    pub fn prefix(index: u64, fps: u8, key: bool, len: usize) -> Vec<u8> {
        let time = index * 100_000 / u64::from(fps.max(1)) * 10 + if key && index > 0 { MARK } else { 0 };
        let mut out = vec![];
        let mut stamp = vec![];
        number(&mut stamp, &[0xe7], time);
        size(&mut out, &[0x1f, 0x43, 0xb6, 0x75], stamp.len() + 9 + 4 + len);
        out.extend_from_slice(&stamp);
        size(&mut out, &[0xa3], 4 + len);
        out.extend_from_slice(&[0x81, 0, 0, 0x80]);
        out
    }
}

struct Worker {
    child: Child,
    /// An NV12 picture and whether it must become a key frame.
    input: SyncSender<(Vec<u8>, bool)>,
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
    fn start(path: &Path, codec: &str, config: VideoEncoderConfig, keys: Keys) -> std::io::Result<Self> {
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
        cmd.args(["-nostdin", "-loglevel", "quiet"]);
        match keys {
            Keys::OnDemand => cmd.args(["-f", "matroska"]),
            Keys::Periodic => cmd.args([
                "-f", "rawvideo", "-pixel_format", "nv12", "-video_size", &size, "-framerate", &fps,
            ]),
        };
        let interval = match keys {
            // Every key frame is requested; this is only a distant upper bound.
            Keys::OnDemand => "1000".to_string(),
            // Bound recovery after an unrecoverable delta to ten frames at
            // 60 Hz, retaining the existing cadence at 30 Hz and below.
            Keys::Periodic => gop(config.fps).to_string(),
        };
        cmd.args([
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
            "-g",
            &interval,
        ]);
        if keys == Keys::OnDemand {
            cmd.args([
                "-fps_mode", "passthrough", "-enc_time_base", "1:1000000",
                "-force_key_frames", marked::FORCE,
                if codec == "h264_nvenc" { "-forced-idr" } else { "-forced_idr" }, "1",
            ]);
        }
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
        let (input, frames) = mpsc::sync_channel::<(Vec<u8>, bool)>(1);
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
                if keys == Keys::OnDemand
                    && stdin.write_all(&marked::header(config.width, config.height, config.fps)).is_err()
                {
                    return;
                }
                let mut index = 0;
                while let Ok((frame, key)) = frames.recv() {
                    if keys == Keys::OnDemand {
                        let prefix = marked::prefix(index, config.fps, key, frame.len());
                        if stdin.write_all(&prefix).is_err() { break; }
                        index += 1;
                    }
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
    keys: Keys,
    software: H264VideoEncoder,
    worker: Option<Worker>,
    failed: bool,
    id: u16,
    /// The next picture must be a key frame (on demand only).
    key_next: bool,
    since_key: u32,
    /// Frames since a viewer last asked for a refresh.
    since_refresh: Option<u32>,
}

impl Accelerated {
    fn new(path: PathBuf, codec: &'static str, keys: Keys, software: H264VideoEncoder) -> Self {
        Self {
            path, codec, keys, software, worker: None, failed: false, id: 0,
            key_next: false, since_key: 0, since_refresh: None,
        }
    }

    fn packet(&mut self, picture: Vec<u8>) -> Option<EncodedFrame> {
        let config = *self.software.config();
        let first = self.worker.is_none();
        if first {
            self.worker = Some(Worker::start(&self.path, self.codec, config, self.keys).ok()?);
        }
        let worker = self.worker.as_mut()?;
        let key = std::mem::take(&mut self.key_next)
            || self.since_key + 1 >= key_interval(config.fps, self.since_refresh);
        worker.input.try_send((picture, key)).ok()?;
        let timeout = Duration::from_millis(if first { 1500 } else { 350 });
        let data = worker.output.recv_timeout(timeout).ok()?;
        let is_keyframe = keyframe(&data)?;
        if worker.require_idr && !is_keyframe {
            return None;
        }
        worker.require_idr = false;
        self.since_key = if is_keyframe { 0 } else { self.since_key + 1 };
        self.since_refresh = self.since_refresh.map(|frames| frames.saturating_add(1));
        worker.until_idr = if is_keyframe {
            gop(config.fps) - 1
        } else {
            worker.until_idr.saturating_sub(1)
        };
        Some(EncodedFrame {
            is_keyframe,
            data: data.into(),
            frame_id: self.id,
        })
    }

    /// Encode pictures nobody will see, until the next one comes out as a key frame.
    fn run_to_key(&mut self, mut frames: u8) -> Option<()> {
        if self.keys == Keys::OnDemand {
            // One picture proves that the session works. A new one starts with a key frame.
            frames = u8::from(self.worker.is_none());
        }
        let config = *self.software.config();
        let pixels = config.width as usize * config.height as usize;
        for _ in 0..frames {
            let mut black = vec![16; pixels + pixels / 2];
            black[pixels..].fill(128);
            self.packet(black)?;
        }
        self.key_next = true;
        self.worker.as_mut()?.require_idr = true;
        Some(())
    }
}

impl FrameEncoder for Accelerated {
    fn prepare_rollback(mut self: Box<Self>) -> Option<Receiver<Box<dyn FrameEncoder>>> {
        let remaining = self.worker.as_ref()?.until_idr;
        let (tx, rx) = mpsc::sync_channel(1);
        // Reuse the session we already own. Finish just its partial GOP off
        // the send thread so a rollback never references discarded frames.
        std::thread::Builder::new().name("screen-rollback".into()).spawn(move || {
            if self.run_to_key(remaining).is_some() {
                let _ = tx.send(self as Box<dyn FrameEncoder>);
            }
        }).ok()?;
        Some(rx)
    }

    fn prepare_upgrade(&self, config: VideoEncoderConfig) -> Option<Receiver<Box<dyn FrameEncoder>>> {
        if self.failed || self.worker.is_none() { return None; }
        let (tx, rx) = mpsc::sync_channel(1);
        let (path, codec, keys) = (self.path.clone(), self.codec, self.keys);
        // A link that needed refreshes a moment ago still does.
        let since_refresh = self.since_refresh;
        // Keep the current encoder until the other GPU session has actually
        // initialized. A driver limiting concurrent sessions can refuse this.
        let _ = std::thread::Builder::new().name("screen-upgrade".into()).spawn(move || {
            let Ok(software) = H264VideoEncoder::with_config(config) else { return };
            let mut candidate = Accelerated::new(path, codec, keys, software);
            candidate.since_refresh = since_refresh;
            // Periodic: consume exactly one GOP off the wire. No desktop pixels enter
            // this thread. The caller checks the first real frame for an IDR.
            if candidate.run_to_key(gop(config.fps)).is_some() {
                let _ = tx.send(Box::new(candidate) as Box<dyn FrameEncoder>);
            }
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
        match self.keys {
            Keys::OnDemand => self.key_next = true,
            Keys::Periodic => self.worker = None,
        }
        self.software.force_keyframe();
    }
    fn request_refresh(&mut self) {
        // The picture on its way may already answer several viewers at once.
        self.key_next |= self.since_key >= u32::from(gop(self.software.config().fps)) / 2;
        self.since_refresh = Some(0);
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
            let picture = bgra_to_nv12(&pixels, self.width() as usize, self.height() as usize);
            if let Some(frame) = self.packet(picture) {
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
        let worker = Worker::start(&path, "h264_nvenc", config, Keys::Periodic).unwrap();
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
            worker.input.send((bgra_to_nv12(&pixels, 1920, 1080), false)).unwrap();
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

    /// Frames at which `encoder` produced key frames, over `count` changing pictures.
    fn keys_of(encoder: &mut Accelerated, count: u32, mut before: impl FnMut(u32, &mut Accelerated)) -> Vec<u32> {
        let (w, h) = (encoder.width() as usize, encoder.height() as usize);
        (0..count).filter(|&n| {
            before(n, encoder);
            let bgra = bytes::Bytes::from(vec![(n * 7 % 200) as u8; w * h * 4]);
            let Ok(EncodeOutcome::Frame(frame)) = encoder.encode_shared_bgra(bgra) else { panic!("frame {n}") };
            assert!(!encoder.failed, "fell back to software at {n}");
            frame.is_keyframe
        }).collect()
    }

    /// Runs with any encoder: `FINCH_FFMPEG` may be a wrapper that maps h264_nvenc to libx264.
    #[test]
    #[ignore = "requires FINCH_FFMPEG that can encode h264_nvenc"]
    fn key_frames_come_on_demand_without_a_new_process() {
        let path = PathBuf::from(std::env::var_os("FINCH_FFMPEG").unwrap());
        assert_eq!(probe_codec(&path, "h264_nvenc"), Some(Keys::OnDemand));
        let config = VideoEncoderConfig { width: 640, height: 360, fps: 60, bitrate_bps: 1_000_000 };
        let software = H264VideoEncoder::with_config(config).unwrap();
        let mut encoder = Accelerated::new(path, "h264_nvenc", Keys::OnDemand, software);
        let mut process = None;
        let keys = keys_of(&mut encoder, 1700, |n, encoder| {
            if n == 1 { process = encoder.worker.as_ref().map(|w| w.child.id()); }
            if n == 150 { encoder.request_refresh(); }
            if n == 152 { encoder.request_refresh(); }
        });
        assert_eq!(encoder.worker.as_ref().map(|w| w.child.id()), process, "the process was replaced");
        assert_eq!(keys[..5], [0, 120, 150, 160, 170], "{keys:?}");
        // Five seconds of short intervals, fifteen of half a second, then calm again.
        assert!(keys.windows(2).any(|k| k[1] - k[0] == 30), "{keys:?}");
        assert_eq!(keys[keys.len() - 1] - keys[keys.len() - 2], 120, "{keys:?}");

        // Both hand-over paths start with a key frame of real pixels.
        let next = encoder.prepare_upgrade(VideoEncoderConfig { bitrate_bps: 2_000_000, ..config }).unwrap();
        let mut next = next.recv_timeout(Duration::from_secs(5)).unwrap();
        let picture = bytes::Bytes::from(vec![90; 640 * 360 * 4]);
        assert!(matches!(next.encode_shared_bgra(picture.clone()), Ok(EncodeOutcome::Frame(f)) if f.is_keyframe));
        let back = Box::new(encoder).prepare_rollback().unwrap();
        let mut back = back.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(back.encode_shared_bgra(picture), Ok(EncodeOutcome::Frame(f)) if f.is_keyframe));
    }

    #[test]
    fn key_interval_is_short_only_after_a_refresh() {
        assert_eq!(key_interval(60, None), 120);
        assert_eq!(key_interval(60, Some(0)), 10);
        assert_eq!(key_interval(60, Some(299)), 10);
        assert_eq!(key_interval(60, Some(300)), 30);
        assert_eq!(key_interval(60, Some(1200)), 120);
        assert_eq!(key_interval(30, Some(0)), 8);
        assert_eq!(key_interval(0, None), 2);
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
        let worker = Worker::start(&path, "h264_nvenc", config, Keys::Periodic).unwrap();
        let mut decoder = openh264::decoder::Decoder::new().unwrap();
        for index in 0..30 {
            worker.input.send((vec![index; 1280 * 720 * 3 / 2], false)).unwrap();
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
