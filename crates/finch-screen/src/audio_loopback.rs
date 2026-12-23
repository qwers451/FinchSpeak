//! # Screen Audio Loopback Capture and Opus Encoding
//!
//! Captures system audio loopback (e.g. WASAPI loopback on Windows) and encodes it
//! into high-fidelity stereo Opus packets for screen sharing sessions.
//!
//! ## Architecture
//!
//! - **CPAL Audio Stream**: Connects to the system audio output device in loopback mode.
//! - **Lock-Free Ring Buffer (`ringbuf`)**: Transmits raw PCM float samples from the CPAL audio
//!   callback to the processing thread without mutexes or memory allocations.
//! - **Audio Resampler & Channel Converter**: Downmixes or upmixes native device channels to stereo
//!   and resamples to 48,000 Hz using linear interpolation.
//! - **Opus Stereo Encoder (`audiopus`)**: Encodes 20 ms stereo frames (960 samples per channel,
//!   1920 total interleaved samples) at 96 kbps in Audio application mode.
//! - **Packet Packaging**: Prepends a strict 20-byte [`MediaHeader`] with [`MediaType::ScreenAudio`] (0x04)
//!   and passes [`MediaPacket`] datagrams to the receiver.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvError, channel};
use std::time::Duration;

use audiopus::coder::Encoder;
use audiopus::{Application, Bitrate, Channels, SampleRate};
use bytes::Bytes;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use ringbuf::HeapRb;
use ringbuf::traits::{Consumer, Producer, Split};

use finch_protocol::media::{MediaPacket, MediaType};
use finch_protocol::{MAX_DATAGRAM_PAYLOAD, MediaHeader};

/// Standard sample rate for FinchSpeak audio pipeline (48,000 Hz).
pub const SAMPLE_RATE: u32 = 48_000;

/// Screen audio is captured and encoded in stereo (2 channels: Left and Right).
pub const CHANNELS: usize = 2;

/// Frame duration for each Opus audio packet (20 ms).
pub const FRAME_DURATION_MS: u32 = 20;

/// Number of audio samples per channel in a 20 ms frame at 48 kHz (960 samples).
pub const SAMPLES_PER_CHANNEL: usize = 960;

/// Total interleaved stereo samples in a 20 ms frame (960 * 2 = 1920 samples: L0, R0, L1, R1, ...).
pub const STEREO_FRAME_SAMPLES: usize = SAMPLES_PER_CHANNEL * CHANNELS;

/// Default Opus encoding bitrate for high-quality stereo screen audio (96 kbps).
pub const DEFAULT_BITRATE_BPS: i32 = 96_000;

/// Maximum payload capacity for an Opus encoded datagram (matches [`MAX_DATAGRAM_PAYLOAD`] = 1160 bytes).
pub const MAX_OPUS_PAYLOAD_SIZE: usize = MAX_DATAGRAM_PAYLOAD;

/// Capacity for the lock-free audio ring buffer (2 seconds of 48 kHz stereo audio = 192,000 samples).
pub const RINGBUF_CAPACITY: usize = 192_000;

/// Errors that can occur during system audio capture and Opus loopback encoding.
#[derive(Debug, thiserror::Error)]
pub enum LoopbackAudioError {
    #[error("WASAPI error: {0}")]
    Wasapi(String),
    #[error("Invalid frame size: expected {expected} samples, got {actual}")]
    InvalidFrameSize { expected: usize, actual: usize },

    #[error("No audio device available for loopback capture")]
    NoDeviceAvailable,

    #[error("Failed to query default stream config: {0}")]
    DefaultConfigError(#[from] cpal::DefaultStreamConfigError),

    #[error("Failed to build CPAL audio stream: {0}")]
    BuildStreamError(#[from] cpal::BuildStreamError),

    #[error("Failed to play CPAL audio stream: {0}")]
    PlayStreamError(#[from] cpal::PlayStreamError),

    #[error("Failed to spawn audio loopback processing thread: {0}")]
    ThreadSpawnError(#[from] std::io::Error),

    #[error("Opus encoder error: {0}")]
    Opus(#[from] audiopus::Error),

    #[error("Media header error: {0}")]
    MediaHeader(#[from] finch_protocol::media::MediaHeaderError),

    #[error("Unsupported audio sample format")]
    UnsupportedSampleFormat,

    #[error("Audio thread channel closed")]
    ChannelClosed,
}

/// Stereo Opus audio encoder for screen sharing audio.
///
/// Encodes 20 ms stereo frames (1920 interleaved samples) at 48 kHz
/// in [`Application::Audio`] mode at 96 kbps.
pub struct ScreenAudioEncoder {
    encoder: Encoder,
    output_buf: [u8; MAX_OPUS_PAYLOAD_SIZE],
}

impl ScreenAudioEncoder {
    /// Create a new stereo Opus encoder configured for 48 kHz high-quality audio.
    ///
    /// Bitrate is specified in kbps (e.g. 96 for 96,000 bps).
    pub fn new(bitrate_kbps: u32) -> Result<Self, LoopbackAudioError> {
        let mut encoder = Encoder::new(SampleRate::Hz48000, Channels::Stereo, Application::Audio)?;

        encoder.set_bitrate(Bitrate::BitsPerSecond((bitrate_kbps * 1000) as i32))?;
        encoder.set_inband_fec(true)?;
        encoder.set_packet_loss_perc(5)?;

        Ok(Self {
            encoder,
            output_buf: [0u8; MAX_OPUS_PAYLOAD_SIZE],
        })
    }

    /// Set encoder bitrate in kbps.
    pub fn set_bitrate(&mut self, bitrate_kbps: u32) -> Result<(), LoopbackAudioError> {
        self.encoder
            .set_bitrate(Bitrate::BitsPerSecond((bitrate_kbps * 1000) as i32))?;
        Ok(())
    }

    /// Encode a 20 ms stereo frame (960 samples per channel, 1920 interleaved samples).
    pub fn encode_stereo(
        &mut self,
        samples: &[f32; STEREO_FRAME_SAMPLES],
    ) -> Result<Bytes, LoopbackAudioError> {
        let len = self
            .encoder
            .encode_float(&samples[..], &mut self.output_buf)?;
        Ok(Bytes::copy_from_slice(&self.output_buf[..len]))
    }

    /// Encode a slice of stereo samples. Must have exactly `STEREO_FRAME_SAMPLES` elements.
    pub fn encode_stereo_slice(&mut self, samples: &[f32]) -> Result<Bytes, LoopbackAudioError> {
        if samples.len() != STEREO_FRAME_SAMPLES {
            return Err(LoopbackAudioError::InvalidFrameSize {
                expected: STEREO_FRAME_SAMPLES,
                actual: samples.len(),
            });
        }
        let len = self.encoder.encode_float(samples, &mut self.output_buf)?;
        Ok(Bytes::copy_from_slice(&self.output_buf[..len]))
    }

    /// Encode a 20 ms stereo frame and build a [`MediaPacket`] with [`MediaType::ScreenAudio`].
    pub fn packetize(
        &mut self,
        channel_id: u32,
        sender_peer_id: u32,
        sequence: u16,
        timestamp: u32,
        is_e2ee: bool,
        samples: &[f32; STEREO_FRAME_SAMPLES],
    ) -> Result<MediaPacket, LoopbackAudioError> {
        let payload = self.encode_stereo(samples)?;
        let mut flags = 0u8;
        if is_e2ee {
            flags |= finch_protocol::media::FLAG_E2EE;
        }

        let header = MediaHeader {
            media_type: MediaType::ScreenAudio,
            channel_id,
            sender_peer_id,
            sequence,
            timestamp,
            frame_id: sequence,
            fragment_index: 0,
            total_fragments: 1,
            flags,
        };

        Ok(MediaPacket::new(header, payload))
    }
}

/// Helper converter that takes raw audio samples at native sample rate and channel count,
/// and produces 48,000 Hz stereo interleaved samples without external heavy dependencies.
pub struct ResamplerConverter {
    source_rate: u32,
    source_channels: usize,
    /// Pending multi-channel samples if incoming slice length was not a multiple of channels.
    pending_channels: Vec<f32>,
    /// Accumulated stereo frames at source sample rate: (left, right).
    stereo_source_buf: Vec<(f32, f32)>,
    /// Accumulated stereo samples at 48,000 Hz: [L0, R0, L1, R1, ...].
    output_buf: Vec<f32>,
    /// Interpolation position counter.
    resample_pos: f64,
}

impl ResamplerConverter {
    /// Create a new channel converter and resampler from `source_rate` and `source_channels` to 48 kHz stereo.
    pub fn new(source_rate: u32, source_channels: usize) -> Self {
        Self {
            source_rate,
            source_channels: source_channels.max(1),
            pending_channels: Vec::with_capacity(source_channels.max(1)),
            stereo_source_buf: Vec::with_capacity(4096),
            output_buf: Vec::with_capacity(STEREO_FRAME_SAMPLES * 2),
            resample_pos: 0.0,
        }
    }

    /// Push incoming raw interleaved PCM samples from the capture stream.
    pub fn push_raw_samples(&mut self, samples: &[f32]) {
        let mut idx = 0;

        // If we had pending partial multi-channel frame from previous call:
        if !self.pending_channels.is_empty() {
            while idx < samples.len() && self.pending_channels.len() < self.source_channels {
                self.pending_channels.push(samples[idx]);
                idx += 1;
            }
            if self.pending_channels.len() == self.source_channels {
                let (l, r) = extract_stereo(&self.pending_channels, self.source_channels);
                self.stereo_source_buf.push((l, r));
                self.pending_channels.clear();
            }
        }

        // Process remaining complete multi-channel frames:
        while idx + self.source_channels <= samples.len() {
            let chunk = &samples[idx..idx + self.source_channels];
            let (l, r) = extract_stereo(chunk, self.source_channels);
            self.stereo_source_buf.push((l, r));
            idx += self.source_channels;
        }

        // Save any leftover partial frame samples:
        if idx < samples.len() {
            self.pending_channels.extend_from_slice(&samples[idx..]);
        }

        // Resample stereo_source_buf to 48,000 Hz:
        if self.source_rate == SAMPLE_RATE {
            // Direct 1:1 transfer
            for &(l, r) in &self.stereo_source_buf {
                self.output_buf.push(l);
                self.output_buf.push(r);
            }
            self.stereo_source_buf.clear();
        } else {
            let ratio = self.source_rate as f64 / SAMPLE_RATE as f64;
            while (self.resample_pos + 1.0) < self.stereo_source_buf.len() as f64 {
                let i = self.resample_pos.floor() as usize;
                let frac = (self.resample_pos - i as f64) as f32;
                let s0 = self.stereo_source_buf[i];
                let s1 = self.stereo_source_buf[i + 1];

                let l = (1.0 - frac) * s0.0 + frac * s1.0;
                let r = (1.0 - frac) * s0.1 + frac * s1.1;

                self.output_buf.push(l);
                self.output_buf.push(r);

                self.resample_pos += ratio;
            }

            // Above 96 kHz one step can pass the end of the block. The rest of it is skipped
            // from the next block.
            let consumed = (self.resample_pos.floor() as usize).min(self.stereo_source_buf.len());
            if consumed > 0 {
                self.stereo_source_buf.drain(0..consumed);
                self.resample_pos -= consumed as f64;
            }
        }
    }

    /// Check if at least one complete 20 ms frame (1920 samples) is ready in the output buffer.
    pub fn has_frame(&self) -> bool {
        self.output_buf.len() >= STEREO_FRAME_SAMPLES
    }

    /// Pop a complete 20 ms frame (1920 samples) if ready.
    pub fn pop_frame(&mut self) -> Option<[f32; STEREO_FRAME_SAMPLES]> {
        if self.output_buf.len() < STEREO_FRAME_SAMPLES {
            return None;
        }

        let mut frame = [0.0f32; STEREO_FRAME_SAMPLES];
        frame.copy_from_slice(&self.output_buf[..STEREO_FRAME_SAMPLES]);
        self.output_buf.drain(0..STEREO_FRAME_SAMPLES);
        Some(frame)
    }
}

/// Downmix or extract stereo channels from a multi-channel frame.
fn extract_stereo(channels: &[f32], count: usize) -> (f32, f32) {
    match count {
        1 => (channels[0], channels[0]),
        _ => (channels[0], channels[1]),
    }
}

/// Where screen audio comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioSourceKind {
    /// Everything the computer plays except this process (Windows 10 2004+).
    AllExceptSelf,
    /// Only this process tree (sharing one window).
    OnlyProcess(u32),
    /// The whole output device, voices from FinchSpeak included. Only on explicit request.
    Device,
}

/// Configuration settings for the screen audio loopback capturer.
#[derive(Debug, Clone)]
pub struct ScreenAudioConfig {
    pub source: AudioSourceKind,
    /// Target voice/media channel ID (u32 session id).
    pub channel_id: u32,
    /// Local sender peer ID (u32 session id).
    pub sender_peer_id: u32,
    /// Opus encoding bitrate in kbps (default: 96 kbps).
    pub bitrate_kbps: u32,
    /// Whether end-to-end encryption flag should be set on packets.
    pub is_e2ee: bool,
    /// Optional specific output device name to capture from. If `None`, defaults to the system default output.
    pub device_name: Option<String>,
}

impl Default for ScreenAudioConfig {
    fn default() -> Self {
        Self {
            source: AudioSourceKind::AllExceptSelf,
            channel_id: 0,
            sender_peer_id: 0,
            bitrate_kbps: 96,
            is_e2ee: false,
            device_name: None,
        }
    }
}

/// Enumerate all available audio output devices that can be captured via loopback.
pub fn list_loopback_devices() -> Result<Vec<String>, LoopbackAudioError> {
    let host = cpal::default_host();
    let mut names = Vec::new();
    if let Ok(devices) = host.output_devices() {
        for device in devices {
            if let Ok(name) = device.name() {
                names.push(name);
            }
        }
    }
    Ok(names)
}

/// WASAPI loopback opens an input stream on an output endpoint only.
fn find_device_by_name<H: HostTrait>(host: &H, target_name: &str) -> Option<H::Device> {
    if let Ok(devices) = host.output_devices() {
        for d in devices {
            if d.name().is_ok_and(|name| name == target_name) {
                return Some(d);
            }
        }
    }
    None
}

/// System audio loopback capturer and Opus encoder.
///
/// Captures output audio via CPAL (WASAPI loopback on Windows), converts it to
/// 48 kHz stereo, encodes into 20 ms Opus packets (96 kbps), and provides
/// [`MediaPacket`] datagrams with [`MediaType::ScreenAudio`] and a 20-byte [`MediaHeader`].
pub struct ScreenAudioCapturer {
    config: ScreenAudioConfig,
    source: AudioSourceKind,
    running: Arc<AtomicBool>,
    _stream: Option<cpal::Stream>,
    #[cfg(windows)]
    process: Option<crate::process_loopback::ProcessLoopback>,
    thread_handle: Option<std::thread::JoinHandle<()>>,
    receiver: Receiver<MediaPacket>,
}

/// Type alias for [`ScreenAudioCapturer`].
pub type AudioLoopback = ScreenAudioCapturer;

impl ScreenAudioCapturer {
    /// Start loopback capture and Opus encoding with the specified configuration.
    pub fn start(config: ScreenAudioConfig) -> Result<Self, LoopbackAudioError> {
        #[cfg(windows)]
        let supported = crate::process_loopback::process_loopback_supported();
        #[cfg(not(windows))]
        let supported = false;
        #[cfg(windows)]
        {
            Self::start_with_sources(
                config,
                supported,
                Self::start_process_capture,
                Self::start_device_capture,
            )
        }
        #[cfg(not(windows))]
        Self::start_with_sources(
            config,
            supported,
            |_, _| Err(LoopbackAudioError::UnsupportedSampleFormat),
            Self::start_device_capture,
        )
    }

    fn start_with_sources(
        config: ScreenAudioConfig,
        supported: bool,
        start_process: impl FnOnce(
            ScreenAudioConfig,
            AudioSourceKind,
        ) -> Result<Self, LoopbackAudioError>,
        start_device: impl FnOnce(ScreenAudioConfig) -> Result<Self, LoopbackAudioError>,
    ) -> Result<Self, LoopbackAudioError> {
        // What was asked for is never widened: the whole device carries the conversation as well,
        // so it needs a decision of the person who shares.
        if config.source == AudioSourceKind::Device {
            return start_device(config);
        }
        if !supported {
            return Err(LoopbackAudioError::Wasapi(
                "HRESULT 0x80004001: process audio capture is unavailable".into(),
            ));
        }
        let source = config.source.clone();
        start_process(config, source)
    }

    #[cfg(windows)]
    fn start_process_capture(
        config: ScreenAudioConfig,
        source: AudioSourceKind,
    ) -> Result<Self, LoopbackAudioError> {
        let (mut prod, cons) = HeapRb::<f32>::new(RINGBUF_CAPACITY).split();
        let (pid, include) = match source {
            AudioSourceKind::OnlyProcess(pid) => (pid, true),
            _ => (std::process::id(), false),
        };
        let process =
            crate::process_loopback::ProcessLoopback::start(pid, include, move |samples| {
                let _ = prod.push_slice(samples);
            })?;
        let running = Arc::new(AtomicBool::new(true));
        let (thread_handle, receiver) = spawn_encoder_thread(
            config.clone(),
            SAMPLE_RATE,
            CHANNELS,
            cons,
            Arc::clone(&running),
            process.alive(),
        )?;
        Ok(Self {
            config,
            source,
            running,
            _stream: None,
            process: Some(process),
            thread_handle: Some(thread_handle),
            receiver,
        })
    }

    fn start_device_capture(config: ScreenAudioConfig) -> Result<Self, LoopbackAudioError> {
        Self::start_device_on(&cpal::default_host(), config)
    }

    fn start_device_on(
        host: &impl HostTrait<Device = cpal::Device>,
        config: ScreenAudioConfig,
    ) -> Result<Self, LoopbackAudioError> {
        let device = match &config.device_name {
            Some(name) => {
                find_device_by_name(host, name).ok_or(LoopbackAudioError::NoDeviceAvailable)?
            }
            None => host
                .default_output_device()
                .ok_or(LoopbackAudioError::NoDeviceAvailable)?,
        };

        // In WASAPI loopback, default_output_config() returns the output format of the device.
        let supported_config = device
            .default_output_config()
            .map_err(LoopbackAudioError::DefaultConfigError)?;

        let sample_format = supported_config.sample_format();
        let stream_config = supported_config.config();
        let source_rate = stream_config.sample_rate.0;
        let source_channels = stream_config.channels as usize;

        // Lock-free ring buffer for real-time CPAL callback to dedicated thread communication
        let rb = HeapRb::<f32>::new(RINGBUF_CAPACITY);
        let (mut prod, cons) = rb.split();

        // WASAPI streams end with their first error, such as a device that was unplugged.
        let alive = Arc::new(AtomicBool::new(true));
        let failed = alive.clone();
        let err_fn = move |err: cpal::StreamError| {
            tracing::error!("CPAL audio loopback stream error: {err}");
            failed.store(false, Ordering::Release);
        };

        let stream = match sample_format {
            cpal::SampleFormat::F32 => device.build_input_stream(
                &stream_config,
                move |data: &[f32], _: &cpal::InputCallbackInfo| {
                    let _ = prod.push_slice(data);
                },
                err_fn,
                None,
            )?,
            cpal::SampleFormat::I16 => device.build_input_stream(
                &stream_config,
                move |data: &[i16], _: &cpal::InputCallbackInfo| {
                    for &s in data {
                        let f = s as f32 / 32768.0;
                        let _ = prod.try_push(f);
                    }
                },
                err_fn,
                None,
            )?,
            cpal::SampleFormat::U16 => device.build_input_stream(
                &stream_config,
                move |data: &[u16], _: &cpal::InputCallbackInfo| {
                    for &s in data {
                        let f = (s as f32 - 32768.0) / 32768.0;
                        let _ = prod.try_push(f);
                    }
                },
                err_fn,
                None,
            )?,
            _ => return Err(LoopbackAudioError::UnsupportedSampleFormat),
        };

        stream.play()?;

        let running = Arc::new(AtomicBool::new(true));
        let (thread_handle, rx) = spawn_encoder_thread(
            config.clone(),
            source_rate,
            source_channels,
            cons,
            Arc::clone(&running),
            alive,
        )?;

        Ok(Self {
            config,
            source: AudioSourceKind::Device,
            running,
            _stream: Some(stream),
            #[cfg(windows)]
            process: None,
            thread_handle: Some(thread_handle),
            receiver: rx,
        })
    }

    /// The capture source actually in use, after fallback.
    pub fn source(&self) -> &AudioSourceKind {
        &self.source
    }

    /// Stop loopback capture and shutdown background processing thread.
    pub fn stop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        self._stream = None;
        #[cfg(windows)]
        {
            self.process = None;
        }
        if let Some(handle) = self.thread_handle.take() {
            let _ = handle.join();
        }
    }

    /// Check if audio capture is currently running.
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    /// Non-blocking receive for the next encoded audio media packet.
    pub fn try_recv(&self) -> Option<MediaPacket> {
        self.receiver.try_recv().ok()
    }

    /// Blocking receive for the next encoded audio media packet.
    pub fn recv(&self) -> Result<MediaPacket, RecvError> {
        self.receiver.recv()
    }

    /// Reference to the internal channel receiver.
    pub fn receiver(&self) -> &Receiver<MediaPacket> {
        &self.receiver
    }

    /// Current capture configuration.
    pub fn config(&self) -> &ScreenAudioConfig {
        &self.config
    }
}

fn spawn_encoder_thread(
    config: ScreenAudioConfig,
    source_rate: u32,
    source_channels: usize,
    mut cons: ringbuf::HeapCons<f32>,
    running: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
) -> Result<(std::thread::JoinHandle<()>, Receiver<MediaPacket>), LoopbackAudioError> {
    let (tx, rx) = channel();
    let running_thread = Arc::clone(&running);
    let thread_config = config;

    let thread_handle = std::thread::Builder::new()
        .name("finch-audio-loopback".to_string())
        .spawn(move || {
            let mut encoder = match ScreenAudioEncoder::new(thread_config.bitrate_kbps) {
                Ok(enc) => enc,
                Err(e) => {
                    tracing::error!("Failed to create ScreenAudioEncoder: {e}");
                    return;
                }
            };

            let mut resampler = ResamplerConverter::new(source_rate, source_channels);
            let mut sequence: u16 = 0;
            let mut timestamp: u32 = 0;
            let mut temp_chunk = [0.0f32; 2048];

            while running_thread.load(Ordering::Relaxed) {
                let read = cons.pop_slice(&mut temp_chunk);
                if read > 0 {
                    resampler.push_raw_samples(&temp_chunk[..read]);

                    while resampler.has_frame() {
                        if let Some(stereo_frame) = resampler.pop_frame() {
                            match encoder.packetize(
                                thread_config.channel_id,
                                thread_config.sender_peer_id,
                                sequence,
                                timestamp,
                                thread_config.is_e2ee,
                                &stereo_frame,
                            ) {
                                Ok(packet) => {
                                    sequence = sequence.wrapping_add(1);
                                    timestamp = timestamp.wrapping_add(SAMPLES_PER_CHANNEL as u32);
                                    if tx.send(packet).is_err() {
                                        // Receiver was dropped, exit processing thread
                                        return;
                                    }
                                }
                                Err(e) => {
                                    tracing::warn!("Failed to packetize loopback audio frame: {e}");
                                }
                            }
                        }
                    }
                } else if !alive.load(Ordering::Acquire) {
                    // The source is gone. Closing the channel tells whoever forwards the sound.
                    return;
                } else {
                    // Sleep briefly to avoid busy-spinning when no audio is playing
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        })
        .map_err(LoopbackAudioError::ThreadSpawnError)?;

    Ok((thread_handle, rx))
}

impl Drop for ScreenAudioCapturer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_screen_audio_encoder_creation() -> Result<(), LoopbackAudioError> {
        let mut encoder = ScreenAudioEncoder::new(96)?;
        encoder.set_bitrate(128)?;
        Ok(())
    }

    #[test]
    fn test_screen_audio_encode_stereo() -> Result<(), LoopbackAudioError> {
        let mut encoder = ScreenAudioEncoder::new(96)?;

        // Create 20 ms synthetic stereo sine wave (440 Hz Left, 880 Hz Right)
        let mut input = [0.0f32; STEREO_FRAME_SAMPLES];
        for i in 0..SAMPLES_PER_CHANNEL {
            let t = i as f32 / SAMPLE_RATE as f32;
            let left_sample = (2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.5;
            let right_sample = (2.0 * std::f32::consts::PI * 880.0 * t).sin() * 0.5;
            input[i * 2] = left_sample;
            input[i * 2 + 1] = right_sample;
        }

        let encoded = encoder.encode_stereo(&input)?;
        assert!(!encoded.is_empty());
        assert!(encoded.len() <= MAX_OPUS_PAYLOAD_SIZE);
        Ok(())
    }

    #[test]
    fn test_screen_audio_packetize_and_parse() -> Result<(), Box<dyn std::error::Error>> {
        let mut encoder = ScreenAudioEncoder::new(96)?;
        let input = [0.0f32; STEREO_FRAME_SAMPLES];

        let packet = encoder.packetize(42, 1001, 7, 6720, true, &input)?;

        // Validate 20-byte MediaHeader properties
        assert_eq!(packet.header.media_type, MediaType::ScreenAudio);
        assert_eq!(packet.header.channel_id, 42);
        assert_eq!(packet.header.sender_peer_id, 1001);
        assert_eq!(packet.header.sequence, 7);
        assert_eq!(packet.header.timestamp, 6720);
        assert_eq!(packet.header.frame_id, 7);
        assert_eq!(packet.header.fragment_index, 0);
        assert_eq!(packet.header.total_fragments, 1);
        assert!(packet.header.is_e2ee());
        assert!(!packet.header.is_silence());

        // Serialize packet and verify strict 20-byte header length + payload length
        let encoded_datagram = packet.encode();
        assert_eq!(
            encoded_datagram.len(),
            finch_protocol::MEDIA_HEADER_SIZE + packet.payload.len()
        );

        // Deserialize datagram back and verify round-trip integrity
        let parsed = MediaPacket::parse(encoded_datagram)?;
        assert_eq!(parsed.header, packet.header);
        assert_eq!(parsed.payload, packet.payload);

        Ok(())
    }

    #[test]
    fn test_screen_audio_invalid_frame_size() -> Result<(), LoopbackAudioError> {
        let mut encoder = ScreenAudioEncoder::new(96)?;
        let short_input = [0.0f32; 1000];

        let result = encoder.encode_stereo_slice(&short_input);
        match result {
            Err(LoopbackAudioError::InvalidFrameSize { expected, actual }) => {
                assert_eq!(expected, STEREO_FRAME_SAMPLES);
                assert_eq!(actual, 1000);
            }
            _ => panic!("Expected InvalidFrameSize error"),
        }
        Ok(())
    }

    #[test]
    fn test_resampler_converter_48k_passthrough() {
        let mut resampler = ResamplerConverter::new(48_000, 2);

        let input_samples = vec![0.1f32; STEREO_FRAME_SAMPLES];
        resampler.push_raw_samples(&input_samples);

        assert!(resampler.has_frame());
        let frame = resampler.pop_frame();
        assert!(frame.is_some());
        assert!(!resampler.has_frame());
    }

    #[test]
    fn test_resampler_converter_mono_to_stereo() {
        let mut resampler = ResamplerConverter::new(48_000, 1);

        // 960 mono samples -> 1920 stereo samples
        let mono_samples = vec![0.25f32; SAMPLES_PER_CHANNEL];
        resampler.push_raw_samples(&mono_samples);

        assert!(resampler.has_frame());
        let frame = resampler.pop_frame().unwrap();
        // Check that mono is duplicated to left and right
        assert_eq!(frame[0], 0.25);
        assert_eq!(frame[1], 0.25);
    }

    #[test]
    fn test_resampler_converter_44100_to_48000() {
        let mut resampler = ResamplerConverter::new(44_100, 2);

        // Feed enough 44.1 kHz stereo samples to produce multiple 48 kHz frames
        // At 44.1 kHz, 20 ms is 882 stereo samples (1764 floats)
        let samples = vec![0.5f32; 1764 * 3];
        resampler.push_raw_samples(&samples);

        assert!(resampler.has_frame());
        let frame = resampler.pop_frame();
        assert!(frame.is_some());
    }

    #[test]
    fn a_step_past_the_end_of_a_block_is_not_a_panic() {
        // 192 kHz takes every fourth frame: 512 is the last one inside 514, the next is 516.
        let mut resampler = ResamplerConverter::new(192_000, 2);
        resampler.push_raw_samples(&[0.5; 1028]);
        assert_eq!(resampler.resample_pos, 2.0);
        assert!(resampler.stereo_source_buf.is_empty());
        let mut frames = 0;
        for _ in 0..40 {
            resampler.push_raw_samples(&[0.5; 1028]);
            while resampler.pop_frame().is_some() { frames += 1; }
        }
        // 41 blocks of 514 at a quarter of the rate.
        assert_eq!(frames, 41 * 514 / 4 / SAMPLES_PER_CHANNEL);
        for rate in [8_000, 44_100, 88_200, 96_000, 176_400, 384_000] {
            let mut resampler = ResamplerConverter::new(rate, 1);
            for len in [1, 2, 3, 7, 441, 513] { resampler.push_raw_samples(&vec![0.1; len]); }
        }
    }

    #[test]
    fn a_dead_source_closes_the_packet_channel_after_its_last_samples() {
        let (mut prod, cons) = HeapRb::<f32>::new(RINGBUF_CAPACITY).split();
        prod.push_slice(&[0.1; STEREO_FRAME_SAMPLES * 3]);
        let alive = Arc::new(AtomicBool::new(false));
        let (thread, packets) = spawn_encoder_thread(ScreenAudioConfig::default(), SAMPLE_RATE, CHANNELS, cons,
            Arc::new(AtomicBool::new(true)), alive).unwrap();
        thread.join().unwrap();
        assert_eq!(packets.iter().count(), 3);
    }

    #[test]
    fn test_device_enumeration() {
        // Enumerate loopback devices without panic
        let _ = list_loopback_devices();
    }
}

#[cfg(test)]
mod source_tests {
    use super::*;

    struct NoOutput;
    impl HostTrait for NoOutput {
        type Device = cpal::Device;
        type Devices = std::iter::Empty<Self::Device>;
        fn is_available() -> bool {
            true
        }
        fn devices(&self) -> Result<Self::Devices, cpal::DevicesError> {
            Ok(std::iter::empty())
        }
        fn default_output_device(&self) -> Option<Self::Device> {
            None
        }
        fn default_input_device(&self) -> Option<Self::Device> {
            panic!("must never request the default microphone")
        }
        fn input_devices(&self) -> Result<cpal::InputDevices<Self::Devices>, cpal::DevicesError> {
            panic!("must never search microphones by name")
        }
    }

    #[test]
    fn fs_047_process_failure_without_output_never_requests_a_microphone() {
        for device_name in [None, Some("Headset".to_owned())] {
            let result = ScreenAudioCapturer::start_with_sources(
                ScreenAudioConfig {
                    device_name,
                    ..Default::default()
                },
                true,
                |_, _| Err(LoopbackAudioError::Wasapi("activation failed".into())),
                |config| ScreenAudioCapturer::start_device_on(&NoOutput, config),
            );
            assert!(matches!(result, Err(LoopbackAudioError::Wasapi(_))));
        }
        for device_name in [None, Some("Headset".to_owned())] {
            let config = ScreenAudioConfig { source: AudioSourceKind::Device, device_name, ..Default::default() };
            let result = ScreenAudioCapturer::start_device_on(&NoOutput, config);
            assert!(matches!(result, Err(LoopbackAudioError::NoDeviceAvailable)));
        }
    }

    /// The device also plays the voices of the room, so nothing but a request for it opens it.
    #[test]
    fn sound_without_finchspeak_never_becomes_the_whole_device() {
        for supported in [true, false] {
            for source in [AudioSourceKind::AllExceptSelf, AudioSourceKind::OnlyProcess(7), AudioSourceKind::Device] {
                let (process, device) = (std::cell::Cell::new(false), std::cell::Cell::new(false));
                let result = ScreenAudioCapturer::start_with_sources(
                    ScreenAudioConfig { source: source.clone(), ..Default::default() },
                    supported,
                    |_, _| { process.set(true); Err(LoopbackAudioError::Wasapi("activation failed".into())) },
                    |_| { device.set(true); Err(LoopbackAudioError::NoDeviceAvailable) },
                );
                assert!(result.is_err());
                let wants_device = source == AudioSourceKind::Device;
                assert_eq!(device.get(), wants_device, "{source:?} {supported}");
                assert_eq!(process.get(), supported && !wants_device, "{source:?} {supported}");
            }
        }
    }
    #[cfg(windows)]
    #[test]
    fn activation_timeout_leaves_time_inside_the_forwarder_deadline() {
        let (_sender, completed) = std::sync::mpsc::channel();
        let started = std::time::Instant::now();
        let result = ScreenAudioCapturer::start_with_sources(
            ScreenAudioConfig::default(),
            true,
            |_, _| {
                crate::process_loopback::wait_for_activation(&completed)?;
                Err(LoopbackAudioError::UnsupportedSampleFormat)
            },
            |_| Err(LoopbackAudioError::NoDeviceAvailable),
        );
        assert!(matches!(result, Err(LoopbackAudioError::Wasapi(_))));
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "the forwarder waits five seconds for the outcome"
        );
    }
    #[test]
    fn only_process_activation_failure_does_not_capture_other_apps() {
        let device_called = std::cell::Cell::new(false);
        let result = ScreenAudioCapturer::start_with_sources(
            ScreenAudioConfig {
                source: AudioSourceKind::OnlyProcess(7),
                ..Default::default()
            },
            true,
            |_, _| {
                Err(LoopbackAudioError::Wasapi(
                    "HRESULT 0x80004005: activation failed".into(),
                ))
            },
            |_| {
                device_called.set(true);
                Err(LoopbackAudioError::NoDeviceAvailable)
            },
        );
        assert!(matches!(result, Err(LoopbackAudioError::Wasapi(_))));
        assert!(
            !device_called.get(),
            "window scope must never expand to the device"
        );
    }
    #[test]
    fn unsupported_only_process_does_not_capture_other_apps() {
        let device_called = std::cell::Cell::new(false);
        let result = ScreenAudioCapturer::start_with_sources(
            ScreenAudioConfig {
                source: AudioSourceKind::OnlyProcess(7),
                ..Default::default()
            },
            false,
            |_, _| panic!("unsupported process capture must not start"),
            |_| {
                device_called.set(true);
                Err(LoopbackAudioError::NoDeviceAvailable)
            },
        );
        assert!(result.is_err());
        assert!(!device_called.get());
    }
    #[cfg(windows)]
    #[test]
    fn capturer_reports_all_except_self() {
        let capture = ScreenAudioCapturer::start(ScreenAudioConfig::default()).unwrap();
        assert_eq!(capture.source(), &AudioSourceKind::AllExceptSelf);
    }
    #[test]
    fn default_config_asks_for_all_except_self() {
        assert_eq!(
            ScreenAudioConfig::default().source,
            AudioSourceKind::AllExceptSelf
        );
    }
}
