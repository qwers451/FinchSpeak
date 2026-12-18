//! Optional low-latency FFmpeg bridge. Only an explicitly configured local executable
//! is used. A worker owns the pipes so a stalled driver cannot block the capture loop.
use super::{
    EncodeOutcome, EncodedFrame, FrameEncoder, H264EncoderError, H264VideoEncoder,
    VideoEncoderConfig,
};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::Duration;

pub fn preferred_encoder(
    config: VideoEncoderConfig,
) -> Result<Box<dyn FrameEncoder>, H264EncoderError> {
    let software = H264VideoEncoder::with_config(config)?;
    let path = std::env::var_os("FINCH_FFMPEG").map(PathBuf::from);
    let Some(path) = path.filter(|p| p.is_absolute() && p.is_file()) else {
        return Ok(Box::new(software));
    };
    let codec = match std::env::var("FINCH_H264_ENCODER").as_deref() {
        Ok("qsv") => "h264_qsv",
        Ok("amf") => "h264_amf",
        Ok("nvenc") | Err(_) => "h264_nvenc",
        _ => return Ok(Box::new(software)),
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

struct Worker {
    child: Child,
    input: SyncSender<Vec<u8>>,
    output: Receiver<Vec<u8>>,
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
            &rate,
            // An active stream should recover within a quarter second without
            // tearing down the device and blocking the next picture on startup.
            "-g",
            &config.fps.clamp(4, 60).div_ceil(4).to_string(),
        ]);
        match codec {
            "h264_nvenc" => cmd.args([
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
        let (input, frames) = mpsc::sync_channel::<Vec<u8>>(1);
        let (packets, output) = mpsc::sync_channel(1);
        let worker = Self {
            child,
            input,
            output,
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
    fn packet(&mut self, pixels: &[u8]) -> Option<EncodedFrame> {
        let first = self.worker.is_none();
        if first {
            self.worker =
                Some(Worker::start(&self.path, self.codec, *self.software.config()).ok()?);
        }
        let worker = self.worker.as_ref()?;
        worker.input.try_send(pixels.to_vec()).ok()?;
        let timeout = Duration::from_millis(if first { 1500 } else { 350 });
        let data = worker.output.recv_timeout(timeout).ok()?;
        let is_keyframe = keyframe(&data)?;
        if first && !is_keyframe {
            return None;
        }
        Some(EncodedFrame {
            is_keyframe,
            data: data.into(),
            frame_id: self.id,
        })
    }
}

impl FrameEncoder for Accelerated {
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
            if let Some(frame) = self.packet(pixels) {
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
        let mut outcome = self.software.encode_bgra(pixels)?;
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
            worker.input.send(vec![index; 1280 * 720 * 4]).unwrap();
            let packet = worker.output.recv_timeout(Duration::from_secs(2)).unwrap();
            if index % 8 == 0 {
                assert_eq!(keyframe(&packet), Some(true), "missing periodic IDR at {index}");
                decoder = openh264::decoder::Decoder::new().unwrap();
            }
            assert!(decoder.decode(&packet).unwrap().is_some());
        }
    }
}
