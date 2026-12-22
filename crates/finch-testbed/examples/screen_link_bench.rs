//! Screen share over an emulated link: in-process server, sender and viewer each behind a UDP
//! bottleneck. No desktop, accounts or external server are used.
//!
//! `BENCH_BITRATE_BPS` (unset: automatic), `BENCH_FPS` (60), `BENCH_SECONDS` (40),
//! `BENCH_LOSS_PERCENT` (0), `BENCH_DELAY_MS` one way per leg (15), `BENCH_RATE_BPS` (0: unlimited),
//! `BENCH_RATE_UNTIL` second at which the limit is lifted (0: never), `BENCH_QUEUE_MS` (100).
//! `BENCH_LEG` = `up`, `down` or `both` selects the impaired leg.
//! `BENCH_VOICE=1` also sends voice beside the video and counts what arrives. `BENCH_WATCH=0`
//! shares without a viewer (the other client still listens in the room).
//! The receive rate counts frames released to the decoder, not frames drawn.
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use std::sync::Mutex;

use bytes::Bytes;
use finch_client_core::screen::{FrameSource, ScreenSharer, ScreenViewer, ShareConfig, ShareHooks};
use finch_client_core::session::SessionEvent;
use finch_protocol::media::{MEDIA_HEADER_SIZE, MediaHeader, MediaType};
use finch_protocol::messages::{ClientMessage, ServerMessage};
use finch_protocol::models::VideoCodec;
use finch_screen::{PixelFormat, RawFrame};
use finch_testbed::client::TestClient;
use finch_testbed::server::TestServer;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use tokio::net::UdpSocket;

const WIDTH: u32 = 1920;
const HEIGHT: u32 = 1080;

fn setting(name: &str, default: f64) -> anyhow::Result<f64> {
    Ok(std::env::var(name).ok().map(|v| v.parse()).transpose()?.unwrap_or(default))
}

/// Prepared pictures, so generating them does not compete with the encoder.
struct Loop {
    frames: Vec<Bytes>,
    index: usize,
    next: Instant,
    step: Duration,
}

impl Loop {
    fn new(fps: u8) -> Self {
        let mut seed = 1u32;
        let frames = (0..24u32).map(|i| {
            let mut data = Vec::with_capacity((WIDTH * HEIGHT * 4) as usize);
            for y in 0..HEIGHT {
                for x in 0..WIDTH {
                    let cell = ((x + i * 6) / 8).wrapping_mul(2654435761) ^ ((y + i * 4) / 16).wrapping_mul(40503);
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    let v = (cell % 140) as u8 + (seed >> 29) as u8;
                    data.extend_from_slice(&[v, v, v, 255]);
                }
            }
            Bytes::from(data)
        }).collect();
        Self { frames, index: 0, next: Instant::now(), step: Duration::from_secs_f64(1.0 / f64::from(fps)) }
    }
}

impl FrameSource for Loop {
    fn next_frame(&mut self) -> Result<RawFrame, String> {
        self.next = (self.next + self.step).max(Instant::now());
        std::thread::sleep(self.next.saturating_duration_since(Instant::now()));
        self.index = (self.index + 1) % self.frames.len();
        Ok(RawFrame::new(WIDTH, HEIGHT, PixelFormat::Bgra, self.frames[self.index].clone()))
    }
}

#[derive(Clone, Copy)]
struct Link {
    loss: f64,
    delay: Duration,
    rate_bps: f64,
    rate_until: Duration,
    queue: Duration,
}

/// One direction: tail-drop queue in front of a fixed-rate link, then constant delay, in order.
struct Direction {
    link: Link,
    free_at: Instant,
    rng: StdRng,
    born: Instant,
    dropped: Arc<AtomicU64>,
}

impl Direction {
    fn depart(&mut self, len: usize) -> Option<tokio::time::Instant> {
        let now = Instant::now();
        let limited = self.link.rate_bps > 0.0
            && (self.link.rate_until.is_zero() || self.born.elapsed() < self.link.rate_until);
        self.free_at = self.free_at.max(now);
        if self.rng.gen_bool(self.link.loss) || (limited && self.free_at - now > self.link.queue) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        if limited {
            self.free_at += Duration::from_secs_f64(len as f64 * 8.0 / self.link.rate_bps);
        } else {
            self.free_at = now;
        }
        Some(tokio::time::Instant::from_std(self.free_at + self.link.delay))
    }
}

async fn proxy(upstream: SocketAddr, link: Link, seed: u64, dropped: Arc<AtomicU64>) -> anyhow::Result<SocketAddr> {
    let near = Arc::new(UdpSocket::bind("127.0.0.1:0").await?);
    let far = Arc::new(UdpSocket::bind("127.0.0.1:0").await?);
    far.connect(upstream).await?;
    let addr = near.local_addr()?;
    let (client_tx, client_rx) = tokio::sync::watch::channel(None::<SocketAddr>);
    for back in [false, true] {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(tokio::time::Instant, Vec<u8>)>();
        let (near_out, far_out, client_rx) = (near.clone(), far.clone(), client_rx.clone());
        tokio::spawn(async move {
            while let Some((at, data)) = rx.recv().await {
                tokio::time::sleep_until(at).await;
                if !back {
                    let _ = far_out.send(&data).await;
                } else if let Some(to) = *client_rx.borrow() {
                    let _ = near_out.try_send_to(&data, to);
                }
            }
        });
        let (near, far, client_tx) = (near.clone(), far.clone(), client_tx.clone());
        let mut direction = Direction {
            link, free_at: Instant::now(), rng: StdRng::seed_from_u64(seed + u64::from(back)),
            born: Instant::now(), dropped: dropped.clone(),
        };
        tokio::spawn(async move {
            let mut buf = vec![0u8; 65_536];
            loop {
                let received = if back { far.recv(&mut buf).await } else {
                    near.recv_from(&mut buf).await.map(|(n, from)| {
                        client_tx.send_replace(Some(from));
                        n
                    })
                };
                let Ok(n) = received else { continue };
                if let Some(at) = direction.depart(n) && tx.send((at, buf[..n].to_vec())).is_err() {
                    return;
                }
            }
        });
    }
    Ok(addr)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let fps = setting("BENCH_FPS", 60.0)? as u8;
    let seconds = setting("BENCH_SECONDS", 40.0)? as u64;
    anyhow::ensure!(matches!(fps, 30 | 60) && (5..=300).contains(&seconds));
    let link = Link {
        loss: (setting("BENCH_LOSS_PERCENT", 0.0)? / 100.0).clamp(0.0, 1.0),
        delay: Duration::from_secs_f64(setting("BENCH_DELAY_MS", 15.0)? / 1000.0),
        rate_bps: setting("BENCH_RATE_BPS", 0.0)?,
        rate_until: Duration::from_secs_f64(setting("BENCH_RATE_UNTIL", 0.0)?),
        queue: Duration::from_secs_f64(setting("BENCH_QUEUE_MS", 100.0)? / 1000.0),
    };
    let clean = Link { loss: 0.0, rate_bps: 0.0, ..link };
    let leg = std::env::var("BENCH_LEG").unwrap_or_else(|_| "both".into());
    anyhow::ensure!(matches!(leg.as_str(), "up" | "down" | "both"));
    let (up_drops, down_drops) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));

    let source = Loop::new(fps);
    let server = TestServer::start().await?;
    let up = proxy(server.quic_addr, if leg == "down" { clean } else { link }, 11, up_drops.clone()).await?;
    let down = proxy(server.quic_addr, if leg == "up" { clean } else { link }, 23, down_drops.clone()).await?;
    let mut a = TestClient::register_via(&server, "sender", up).await?;
    let mut b = TestClient::register_via(&server, "viewer", down).await?;
    let (_, voice) = a.join_voice().await?;
    b.join_voice().await?;
    let (peer, user) = (a.session.session_peer_id, a.session.user_id);
    let (tx, rx) = (a.session.connection.clone(), b.session.connection.clone());
    a.send(ClientMessage::StartScreenShare { epoch: 1, codec: VideoCodec::H264, width: WIDTH, height: HEIGHT, fps }).await?;
    // Moments at which the sent picture changed size or target.
    let changes = Arc::new(Mutex::new((Instant::now(), 0u32, 0u32)));
    let seen = changes.clone();
    let sharer = Arc::new(ScreenSharer::start_with_hooks(
        tx.clone(), tokio::runtime::Handle::current(), voice, peer,
        ShareConfig {
            fps,
            bitrate_bps: std::env::var("BENCH_BITRATE_BPS").ok().map(|s| s.parse()).transpose()?,
        },
        Box::new(source),
        ShareHooks {
            epoch: 1,
            on_stats: Some(Box::new(move |s| {
                println!(
                    "TX {}x{} sent={:.1} skip={} drop={} ms={:.1} kbps={} target={}",
                    s.width, s.height, s.sent_fps, s.skipped_frames, s.dropped_frames, s.encode_ms,
                    s.bitrate_kbps, s.target_bitrate_kbps);
                if let Ok(mut last) = seen.lock()
                    && (s.height, s.target_bitrate_kbps) != (last.1, last.2)
                {
                    println!("CHANGE t={:.0} {}p target={}", last.0.elapsed().as_secs_f64(), s.height, s.target_bitrate_kbps);
                    (last.1, last.2) = (s.height, s.target_bitrate_kbps);
                }
            })),
            ..Default::default()
        },
        |why| eprintln!("stopped: {why}"),
    ));
    let voice_sent = Arc::new(AtomicU64::new(0));
    if setting("BENCH_VOICE", 0.0)? > 0.0 {
        let (connection, count) = (tx.clone(), voice_sent.clone());
        tokio::spawn(async move {
            let mut clock = tokio::time::interval(Duration::from_millis(20));
            for n in 0u32.. {
                clock.tick().await;
                let mut header = MediaHeader::new_video_delta(voice, peer, n as u16, n * 20, 0, 0, 1, false);
                header.media_type = MediaType::Audio;
                let mut packet = header.to_bytes().to_vec();
                packet.resize(MEDIA_HEADER_SIZE + 160, 7);
                if connection.send_datagram(packet.into()).is_err() { return; }
                count.fetch_add(1, Ordering::Relaxed);
            }
        });
    }
    let feedback = sharer.clone();
    tokio::spawn(async move {
        loop {
            match a.next_event(Duration::from_secs(600)).await {
                Ok(SessionEvent::Control(ServerMessage::ScreenLoss)) => feedback.request_refresh(true),
                Ok(SessionEvent::Control(ServerMessage::KeyframeRequested)) => feedback.request_keyframe(),
                Ok(_) => {}
                Err(_) => return,
            }
        }
    });

    // Subscribe only after the server knows about the share, even over a slow uplink.
    b.expect_control(Duration::from_secs(10), |event| matches!(event, ServerMessage::ScreenShareStarted { .. }).then_some(())).await?;
    if setting("BENCH_WATCH", 1.0)? == 0.0 {
        let (at, before) = (Instant::now(), tx.stats().udp_tx.bytes);
        let sent_before = voice_sent.load(Ordering::Relaxed);
        let mut heard = 0u64;
        while at.elapsed() < Duration::from_secs(seconds) {
            if let Ok(SessionEvent::Datagram(_)) = b.next_event(Duration::from_millis(100)).await { heard += 1; }
        }
        println!("SUMMARY unwatched uplink={:.0} kbit/s voice={heard}/{}",
            (tx.stats().udp_tx.bytes - before) as f64 * 8.0 / at.elapsed().as_secs_f64() / 1000.0,
            voice_sent.load(Ordering::Relaxed) - sent_before);
        std::process::exit(0);
    }
    b.send(ClientMessage::SubscribeScreenPeer { target_user_id: user, target_peer_id: peer, attempt_id: 1 }).await?;
    let epoch = b.expect_control(Duration::from_secs(6), |event| match event {
        ServerMessage::ScreenSubscriptionResult { epoch, .. } => *epoch,
        _ => None,
    }).await?;
    b.send(ClientMessage::ConfirmScreenSubscription { target_user_id: user, target_peer_id: peer, attempt_id: 1, epoch }).await?;

    let mut viewer = ScreenViewer::new();
    viewer.expect_epoch(epoch);
    let (start, mut window, mut last) = (Instant::now(), Instant::now(), Instant::now());
    let mut first = None;
    let (mut heard, voice_before) = (0u64, voice_sent.load(Ordering::Relaxed));
    let mut gaps_over = [0u32; 3];
    let (mut gap, mut rates, mut gaps, mut requests) = (Duration::ZERO, Vec::new(), Vec::new(), 0);
    while start.elapsed() < Duration::from_secs(seconds) {
        let now = Instant::now();
        if window.elapsed() >= Duration::from_secs(2) {
            let stats = viewer.take_stats();
            let rate = f64::from(stats.frames) / window.elapsed().as_secs_f64();
            println!("RX t={} fps={rate:.1} maxGap={}ms req={} dropped={} rtt={}/{}ms cwnd={} link_drops={}/{}",
                start.elapsed().as_secs(), gap.as_millis(), stats.keyframe_requests, stats.dropped_frames,
                tx.rtt().as_millis(), rx.rtt().as_millis(), tx.stats().path.cwnd,
                up_drops.load(Ordering::Relaxed), down_drops.load(Ordering::Relaxed));
            rates.push(rate);
            gaps.push(gap);
            requests += stats.keyframe_requests;
            gap = Duration::ZERO;
            window = now;
        }
        if viewer.take_keyframe_request(now) {
            b.send(ClientMessage::RequestKeyframe { loss: viewer.has_network_gap(), target_peer_id: peer }).await?;
        }
        viewer.tick(now);
        let frames = match b.next_event(Duration::from_millis(20)).await {
            Ok(SessionEvent::Datagram(bytes)) => {
                let header = MediaHeader::from_slice(&bytes[..MEDIA_HEADER_SIZE])?;
                heard += u64::from(header.media_type == MediaType::Audio);
                if header.media_type != MediaType::VideoDelta { continue; }
                viewer.on_delta_fragment(&header, bytes.slice(MEDIA_HEADER_SIZE..), now)
            }
            Ok(SessionEvent::UniStreamStarted { header }) => {
                viewer.keyframe_stream_started(&header, now);
                continue;
            }
            Ok(SessionEvent::UniStream { header, payload }) => viewer.on_keyframe(&header, payload, now),
            _ => continue,
        };
        if !frames.is_empty() {
            let pause = last.elapsed();
            if first.is_none() {
                first = Some(start.elapsed());
            } else {
                for (count, limit) in gaps_over.iter_mut().zip([100, 250, 500]) {
                    *count += u32::from(pause >= Duration::from_millis(limit));
                }
            }
            gap = gap.max(pause);
            last = Instant::now();
        }
    }
    // A pause that lasts to the end has no next frame to reveal it.
    gaps.push(gap.max(last.elapsed()));
    // The first window includes the subscription and the encoder start.
    let mut settled = rates.split_off(1.min(rates.len()));
    settled.sort_by(f64::total_cmp);
    anyhow::ensure!(!settled.is_empty(), "no complete window");
    println!("SUMMARY median={:.1} min={:.1} max_gap={}ms requests={requests}",
        settled[settled.len() / 2], settled[0],
        gaps.iter().skip(1).max().map_or(0, Duration::as_millis));
    println!("SUMMARY first_frame={}ms pauses>=100/250/500ms={}/{}/{}",
        first.map_or("never".into(), |at| at.as_millis().to_string()), gaps_over[0], gaps_over[1], gaps_over[2]);
    let spoken = voice_sent.load(Ordering::Relaxed) - voice_before;
    if spoken > 0 { println!("SUMMARY voice={heard}/{spoken} ({:.1}% lost)", 100.0 - heard as f64 * 100.0 / spoken as f64); }
    // Threads of the share block on exit; the process is done with them.
    std::process::exit(0);
}
