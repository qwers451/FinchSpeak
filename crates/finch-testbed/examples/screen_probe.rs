//! Synthetic media probe for a fresh isolated server. No desktop or microphone access.
use dashmap::DashMap;
use finch_client_core::{api::ApiClient, screen::ShareHooks};

use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use finch_client_core::screen::{FrameSource, ScreenSharer, ScreenViewer, ShareConfig};
use finch_client_core::session::SessionEvent;
use finch_protocol::media::{MEDIA_HEADER_SIZE, MediaHeader, MediaType};
use finch_protocol::messages::{ClientMessage, ServerMessage};
use finch_protocol::models::VideoCodec;
use finch_screen::{PixelFormat, RawFrame};
use finch_testbed::client::TestClient;

use openh264::decoder::Decoder;

const WIDTH: u32 = 1920;
const HEIGHT: u32 = 1080;

/// Moving tiles and deterministic noise at about 60 FPS.
struct Animation(u32, Instant, Duration);

impl FrameSource for Animation {
    fn next_frame(&mut self) -> Result<RawFrame, String> {
        // Schedule by deadline so generating the image does not reduce the input FPS.
        self.1 = (self.1 + self.2).max(Instant::now());
        self.0 += 1;
        let mut seed = self.0;
        let mut data = Vec::with_capacity((WIDTH * HEIGHT * 4) as usize);
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let cell = ((x + self.0 * 6) / 8).wrapping_mul(2654435761)
                    ^ ((y + self.0 * 4) / 16).wrapping_mul(40503);
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let v = (cell % 140) as u8 + (seed >> 27) as u8;
                data.extend_from_slice(&[v, v, v, 255]);
            }
        }
        std::thread::sleep(self.1.saturating_duration_since(Instant::now()));
        Ok(RawFrame::new(
            WIDTH,
            HEIGHT,
            PixelFormat::Bgra,
            Bytes::from(data),
        ))
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<_> = std::env::args().collect();
    anyhow::ensure!(
        args.len() == 4,
        "usage: screen_probe https-origin quic-address colon-SHA256"
    );
    anyhow::ensure!(
        args[1].starts_with("https://127.0.0.1:")
            && std::env::var("FINCH_DISPOSABLE_SERVER").as_deref() == Ok("1"),
        "Register test accounts only on a disposable server with loopback HTTPS and FINCH_DISPOSABLE_SERVER=1"
    );
    let password = uuid::Uuid::new_v4().to_string();
    let pins = Arc::new(DashMap::new());
    pins.insert("127.0.0.1".to_string(), args[3].clone());
    let mut api = ApiClient::with_tofu(&args[1], pins)?;
    api.verify_trust().await?; // no credentials before certificate verification
    let admin = api
        .register("probeadmin", &password, "Compatibility Admin")
        .await?;
    api.set_token(admin.token);
    let invite = api.create_invite(Some(1), Some(1)).await?;
    api.register_with_invite(
        "probeviewer",
        &password,
        "Compatibility Member",
        &invite.code,
    )
    .await?;
    let mut a = TestClient::connect_external(
        &args[1],
        args[2].parse()?,
        "probeadmin",
        &password,
        &args[3],
    )
    .await?;
    let mut b = TestClient::connect_external(
        &args[1],
        args[2].parse()?,
        "probeviewer",
        &password,
        &args[3],
    )
    .await?;

    let (_, voice_short) = a.join_voice().await?;
    b.join_voice().await?;
    let tx = a.session.connection.clone();
    let rx = b.session.connection.clone();
    let fps = std::env::var("PROBE_FPS")
        .unwrap_or_else(|_| "30".into())
        .parse::<u8>()?;
    anyhow::ensure!(matches!(fps, 30 | 60));
    let a_peer = a.session.session_peer_id;
    let a_user = a.session.user_id;

    a.send(ClientMessage::StartScreenShare {
        epoch: 1,
        codec: VideoCodec::H264,
        width: WIDTH,
        height: HEIGHT,
        fps,
    })
    .await?;
    let sharer = Arc::new(ScreenSharer::start_with_hooks(
        a.session.connection.clone(),
        tokio::runtime::Handle::current(),
        voice_short,
        a_peer,
        ShareConfig {
            fps,
            bitrate_bps: std::env::var("PROBE_BITRATE_BPS")
                .ok()
                .map(|s| s.parse())
                .transpose()?,
        },
        Box::new(Animation(0, Instant::now(), Duration::from_secs_f64(1.0 / f64::from(fps)))),
        ShareHooks {
            epoch: 1,
            on_stats: Some(Box::new(|s| {
                println!(
                    "TX {}x{} cap={:.1} encoded={:.1} sent={:.1} skip={} drop={} ms={:.1} kbps={} target={} fps_limit={}",
                    s.width,
                    s.height,
                    s.captured_fps,
                    s.encoded_fps,
                    s.sent_fps,
                    s.skipped_frames,
                    s.dropped_frames,
                    s.encode_ms,
                    s.bitrate_kbps,
                    s.target_bitrate_kbps,
                    s.target_fps
                )
            })),
            ..Default::default()
        },
        |why| eprintln!("stopped: {why}"),
    ));

    // The sharer's side of the control stream: forward key frame requests to the encoder.
    let key_requests = {
        let sharer = sharer.clone();
        tokio::spawn(async move {
            let mut seen = 0u32;
            while let Ok(event) = a.next_event(Duration::from_secs(20)).await {
                if matches!(event, SessionEvent::Control(ServerMessage::ScreenLoss)) {
                    sharer.request_refresh(true);
                }
                if matches!(
                    event,
                    SessionEvent::Control(ServerMessage::KeyframeRequested)
                ) {
                    seen += 1;
                    sharer.request_keyframe();
                }
            }
            seen
        })
    };

    // Bob subscribes late, so he starts in the middle of the stream.
    tokio::time::sleep(Duration::from_millis(600)).await;
    b.send(ClientMessage::SubscribeScreenPeer {
        target_user_id: a_user,
        target_peer_id: a_peer,
        attempt_id: 1,
    })
    .await?;
    let epoch = b
        .expect_control(Duration::from_secs(6), |event| match event {
            ServerMessage::ScreenSubscriptionResult { epoch, .. } => *epoch,
            _ => None,
        })
        .await?;
    b.send(ClientMessage::ConfirmScreenSubscription {
        target_user_id: a_user,
        target_peer_id: a_peer,
        attempt_id: 1,
        epoch,
    })
    .await?;

    let mut viewer = ScreenViewer::new();
    viewer.expect_epoch(epoch);
    let mut decoder = Decoder::new()?;
    let (mut decoded, mut first_was_key) = (0, None);
    let start = Instant::now();
    let mut window = start;
    let mut last = start;
    let mut prev = 0;
    let mut gap = 0;
    let mut starts = 0;
    let mut keys = 0;
    let mut received = rx.stats().udp_rx.bytes;
    // A longer run exercises multiple quality recovery windows.
    let seconds = std::env::var("PROBE_SECONDS").ok()
        .map(|s| s.parse::<u64>()).transpose()?.unwrap_or(32);
    anyhow::ensure!((5..=180).contains(&seconds));
    let deadline = start + Duration::from_secs(seconds);
    while Instant::now() < deadline {
        let now = Instant::now();
        if window.elapsed().as_secs() >= 2 {
            let a = tx.stats();
            let b = rx.stats();
            let stats = viewer.take_stats();
            println!(
                "RX t={} fps={:.1} maxGap={}ms req={} dropped={} rtt={}/{}ms loss={}/{} cwnd={} keys={keys}/{starts} rx_kbps={}",
                start.elapsed().as_secs(),
                (decoded - prev) as f32 / window.elapsed().as_secs_f32(),
                gap,
                stats.keyframe_requests,
                stats.dropped_frames,
                tx.rtt().as_millis(),
                rx.rtt().as_millis(),
                a.path.lost_packets,
                b.path.lost_packets,
                a.path.cwnd,
                (b.udp_rx.bytes - received) * 8 / window.elapsed().as_millis().max(1) as u64
            );
            received = b.udp_rx.bytes;
            starts = 0;
            keys = 0;
            window = now;
            prev = decoded;
            gap = 0;
        }
        if viewer.take_keyframe_request(now) {
            b.send(ClientMessage::RequestKeyframe {
                loss: viewer.has_network_gap(),
                target_peer_id: a_peer,
            })
            .await?;
        }
        viewer.tick(now);
        let frames = match b.next_event(Duration::from_millis(50)).await {
            Ok(SessionEvent::Datagram(bytes)) => {
                let header = MediaHeader::from_slice(&bytes[..MEDIA_HEADER_SIZE])?;
                if header.media_type != MediaType::VideoDelta {
                    continue;
                }
                viewer.on_delta_fragment(&header, bytes.slice(MEDIA_HEADER_SIZE..), now)
            }
            Ok(SessionEvent::UniStreamStarted { header }) => {
                starts += 1;
                viewer.keyframe_stream_started(&header, now);
                Vec::new()
            }
            Ok(SessionEvent::UniStream { header, payload }) => {
                keys += 1;
                viewer.on_keyframe(&header, payload, now)
            }
            _ => Vec::new(),
        };
        for frame in frames {
            let _picture = decoder
                .decode(&frame.data)?
                .ok_or_else(|| anyhow::anyhow!("no picture"))?;
            let at = Instant::now();
            gap = gap.max(at.duration_since(last).as_millis());
            last = at;
            first_was_key.get_or_insert(frame.is_keyframe);
            decoded += 1;
        }
    }

    println!("decoded={decoded} first_key={first_was_key:?}");
    key_requests.abort();
    let _ = key_requests.await;
    anyhow::ensure!(decoded > 0 && first_was_key == Some(true));
    Ok(())
}
