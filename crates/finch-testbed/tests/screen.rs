//! Screen share scenarios at protocol level: IDR over uni-streams, deltas over datagrams.

use std::time::{Duration, Instant};

use finch_client_core::session::SessionEvent;
use finch_protocol::media::{MediaHeader, MEDIA_HEADER_SIZE};
use finch_protocol::messages::{ClientMessage, ServerMessage};
use finch_protocol::models::{ShareEndReason, VideoCodec};
use finch_screen::{slice_p_frame, FrameAssembler};
use finch_testbed::client::TestClient;
use finch_testbed::server::TestServer;

const WAIT: Duration = Duration::from_secs(2);

async fn start_share(server: &TestServer) -> anyhow::Result<(TestClient, TestClient, u32)> {
    let mut a = TestClient::register(server, "alice").await?;
    let mut b = TestClient::register(server, "bob").await?;
    let (_, voice_short) = a.join_voice().await?;
    b.join_voice().await?;

    a.send(ClientMessage::StartScreenShare { epoch: 0,
        codec: VideoCodec::H264,
        width: 1280,
        height: 720,
        fps: 30,
    })
    .await?;
    let a_peer = a.session.session_peer_id;
    b.expect_control(WAIT, |m| match m {
        ServerMessage::ScreenShareStarted { peer_id, .. } if *peer_id == a_peer => Some(()),
        _ => None,
    })
    .await?;
    Ok((a, b, voice_short))
}

async fn streamer_and_viewer(server: &TestServer) -> anyhow::Result<(TestClient, TestClient, u32)> {
    let (a, b, voice_short) = start_share(server).await?;
    b.send(ClientMessage::SubscribeScreenShare { target_user_id: a.session.user_id }).await?;
    // Subscribing has no acknowledgement; give the server a moment to register it.
    tokio::time::sleep(Duration::from_millis(200)).await;
    Ok((a, b, voice_short))
}

#[tokio::test]
async fn subscribe_selected_peer_after_another_login() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let (a, mut b, voice_short) = start_share(&server).await?;
    let api = server.api()?;
    let auth = api.login("alice", finch_testbed::client::TEST_PASSWORD).await?;
    let (other, _events) = finch_testbed::client::connect_with_token(&server, &auth.token).await?;
    assert!(b.session.initial_state.features.iter().any(|f| f == "screen-peer"));
    let id = a.session.user_id;
    let a_peer = a.session.session_peer_id;
    for (attempt_id, target_user_id, target_peer_id, expected) in [
        (1, id, other.session_peer_id, None),
        (2, b.session.user_id, a_peer, None),
        (3, id, a_peer, Some(0)),
    ] {
        b.send(ClientMessage::SubscribeScreenPeer { target_user_id, target_peer_id, attempt_id }).await?;
        let epoch = b.expect_control(WAIT, |m| match m {
            ServerMessage::ScreenSubscriptionResult { attempt_id: n, target_peer_id: p, epoch }
                if *n == attempt_id && *p == target_peer_id => Some(*epoch),
            _ => None,
        }).await?;
        assert_eq!(epoch, expected);
    }

    send_small_keyframe(&a, voice_short, 1).await?;
    assert!(tokio::time::timeout(Duration::from_millis(200), async {
        while let Ok(event) = b.next_event(WAIT).await {
            if matches!(event, SessionEvent::UniStream { .. }) { return; }
        }
    }).await.is_err(), "the server must wait until the decoder has installed the share epoch");

    for (epoch, expected) in [(1, false), (0, true)] {
        b.send(ClientMessage::ConfirmScreenSubscription {
            target_user_id: id, target_peer_id: a_peer, attempt_id: 3, epoch,
        }).await?;
        let accepted = b.expect_control(WAIT, |m| match m {
            ServerMessage::ScreenSubscriptionConfirmed { attempt_id: 3, target_peer_id, accepted }
                if *target_peer_id == a_peer => Some(*accepted),
            _ => None,
        }).await?;
        assert_eq!(accepted, expected);
    }
    send_small_keyframe(&a, voice_short, 2).await?;
    loop {
        if let SessionEvent::UniStream { header, payload } = b.next_event(WAIT).await? {
            assert_eq!(header.sender_peer_id, a_peer);
            assert_eq!(header.frame_id, 2);
            assert_eq!(payload.as_ref(), &[1, 2, 3]);
            break;
        }
    }
    Ok(())
}

async fn send_small_keyframe(a: &TestClient, voice_short: u32, frame_id: u16) -> anyhow::Result<()> {
    let header = MediaHeader::new_video_key(voice_short, a.session.session_peer_id, frame_id, 1000 * u32::from(frame_id), frame_id, false);
    let mut uni = a.session.connection.open_uni().await?;
    uni.write_all(&header.to_bytes()).await?;
    uni.write_all(&[1, 2, 3]).await?;
    uni.finish()?;
    Ok(())
}

#[tokio::test]
async fn screen_share_keyframe_and_deltas() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let (a, mut b, voice_short) = streamer_and_viewer(&server).await?;
    let a_peer = a.session.session_peer_id;

    let keyframe: Vec<u8> = (0..64 * 1024).map(|i| (i % 251) as u8).collect();
    let key_header = MediaHeader::new_video_key(voice_short, a_peer, 0, 1000, 1, false);
    let mut uni = a.session.connection.open_uni().await?;
    uni.write_all(&key_header.to_bytes()).await?;
    uni.write_all(&keyframe).await?;
    uni.finish()?;

    let (header, payload) = loop {
        if let SessionEvent::UniStream { header, payload } = b.next_event(WAIT).await? {
            break (header, payload);
        }
    };
    assert_eq!(payload.as_ref(), keyframe.as_slice());

    let mut assembler = FrameAssembler::new();
    assembler.on_keyframe_received(header.frame_id, header.timestamp, payload);

    let delta: Vec<u8> = (0..5000).map(|i| (i % 199) as u8).collect();
    for packet in slice_p_frame(voice_short, a_peer, 1, 2, 1033, &delta, false) {
        a.session.send_datagram(packet.encode())?;
    }

    let mut assembled = None;
    while assembled.is_none() {
        let dgram = b.wait_datagram(WAIT).await?;
        let hdr = MediaHeader::from_slice(&dgram[..MEDIA_HEADER_SIZE])?;
        assembled = assembler.push_fragment(&hdr, dgram.slice(MEDIA_HEADER_SIZE..), Instant::now());
    }
    let frame = assembled.unwrap_or_else(|| unreachable!());
    assert_eq!(frame.data.as_ref(), delta.as_slice());
    Ok(())
}

#[tokio::test]
async fn keyframe_request_forwarded() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let (mut a, b, _) = streamer_and_viewer(&server).await?;

    b.send(ClientMessage::RequestKeyframe { loss: false, target_peer_id: a.session.session_peer_id }).await?;
    a.expect_control(Duration::from_secs(1), |m| match m {
        ServerMessage::KeyframeRequested => Some(()),
        _ => None,
    })
    .await?;
    Ok(())
}

/// Only members of the streamer's voice room may watch (AUD-017).
#[tokio::test]
async fn outsider_cannot_subscribe_to_screen() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let (a, _b, voice_short) = streamer_and_viewer(&server).await?;
    let mut outsider = TestClient::register(&server, "mallory").await?;
    outsider
        .send(ClientMessage::SubscribeScreenShare { target_user_id: a.session.user_id })
        .await?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    outsider.drain_datagrams();

    let delta: Vec<u8> = vec![1u8; 3000];
    for packet in slice_p_frame(voice_short, a.session.session_peer_id, 1, 2, 1033, &delta, false) {
        a.session.send_datagram(packet.encode())?;
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(outsider.drain_datagrams().is_empty(), "outsider received the screen stream");
    Ok(())
}

async fn send_keyframe(a: &TestClient, voice_short: u32, frame_id: u16, size: usize) -> anyhow::Result<()> {
    let header = MediaHeader::new_video_key(voice_short, a.session.session_peer_id, 0, 1000, frame_id, false);
    let mut uni = a.session.connection.open_uni().await?;
    uni.write_all(&header.to_bytes()).await?;
    uni.write_all(&vec![(frame_id % 251) as u8; size]).await?;
    uni.finish()?;
    Ok(())
}

async fn next_keyframe(viewer: &mut TestClient, timeout: Duration) -> anyhow::Result<(MediaHeader, usize)> {
    loop {
        if let SessionEvent::UniStream { header, payload } = viewer.next_event(timeout).await? {
            return Ok((header, payload.len()));
        }
    }
}

/// A 1080p IDR is several MB; the server must forward it (AUD-035: it used to cut at 1 MB while
/// the client accepts 10 MB).
#[tokio::test]
async fn large_keyframe_is_forwarded() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let (a, mut b, voice_short) = streamer_and_viewer(&server).await?;

    send_keyframe(&a, voice_short, 1, 3 * 1024 * 1024).await?;
    let (header, len) = next_keyframe(&mut b, Duration::from_secs(5)).await?;
    assert_eq!((header.frame_id, len), (1, 3 * 1024 * 1024));
    Ok(())
}

/// Keyframe streams are read independently: one that never finishes must not hold up the next
/// (AUD-035: they used to be read one at a time).
#[tokio::test]
async fn stalled_keyframe_stream_does_not_block_the_next() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let (a, mut b, voice_short) = streamer_and_viewer(&server).await?;

    let stalled_header = MediaHeader::new_video_key(voice_short, a.session.session_peer_id, 0, 1000, 1, false);
    let mut stalled = a.session.connection.open_uni().await?;
    stalled.write_all(&stalled_header.to_bytes()).await?;
    stalled.write_all(&[1u8; 100]).await?; // never finished

    send_keyframe(&a, voice_short, 2, 64 * 1024).await?;
    let (header, len) = next_keyframe(&mut b, WAIT).await?;
    assert_eq!((header.frame_id, len), (2, 64 * 1024));
    drop(stalled);
    Ok(())
}

/// A legacy sender cannot label the old stream by share, even though its header
/// was read before stopping. The body must never reach the next subscription.
#[tokio::test]
async fn restarted_share_drops_a_legacy_idr_already_being_read() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let (a, mut b, voice_short) = streamer_and_viewer(&server).await?;
    let peer = a.session.session_peer_id;
    let header = MediaHeader::new_video_key(voice_short, peer, 0, 1000, 1, false);
    let mut stale = a.session.connection.open_uni().await?;
    stale.write_all(&header.to_bytes()).await?;
    // Fill the stream window so the old body is already being read.
    tokio::time::timeout(WAIT, stale.write_all(&vec![1; 4 * 1024 * 1024])).await??;

    a.send(ClientMessage::StopScreenShare).await?;
    b.expect_control(WAIT, stopped_for(peer)).await?;
    a.send(ClientMessage::StartScreenShare {
        epoch: 0, codec: VideoCodec::H264, width: 1280, height: 720, fps: 30,
    }).await?;
    b.expect_control(WAIT, |message| match message {
        ServerMessage::ScreenShareStarted { peer_id, .. } if *peer_id == peer => Some(()),
        _ => None,
    }).await?;
    b.send(ClientMessage::SubscribeScreenPeer {
        target_user_id: a.session.user_id, target_peer_id: peer, attempt_id: 1,
    }).await?;
    let epoch = b.expect_control(WAIT, |message| match message {
        ServerMessage::ScreenSubscriptionResult { attempt_id: 1, epoch, .. } => *epoch,
        _ => None,
    }).await?;
    b.send(ClientMessage::ConfirmScreenSubscription {
        target_user_id: a.session.user_id, target_peer_id: peer, attempt_id: 1, epoch,
    }).await?;
    assert!(b.expect_control(WAIT, |message| match message {
        ServerMessage::ScreenSubscriptionConfirmed { attempt_id: 1, accepted, .. } => Some(*accepted),
        _ => None,
    }).await?);

    stale.finish()?;
    assert!(next_keyframe(&mut b, Duration::from_millis(350)).await.is_err(),
        "the old capture reached the new subscription");
    send_small_keyframe(&a, voice_short, 2).await?;
    let (header, _) = next_keyframe(&mut b, WAIT).await?;
    assert_eq!(header.frame_id, 2);
    assert_eq!(header.flags >> 2, epoch);
    Ok(())
}

fn sharing_flag(client: &TestClient, peer_id: u32) -> Option<bool> {
    client
        .session
        .initial_state
        .voice_states
        .iter()
        .find(|state| state.peer_id == peer_id)
        .map(|state| state.sharing_screen)
}

/// Someone who joins after the share started must learn about it from the state snapshot.
#[tokio::test]
async fn late_joiner_sees_who_is_sharing() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let (a, _b, _) = streamer_and_viewer(&server).await?;
    let a_peer = a.session.session_peer_id;

    let late = TestClient::register(&server, "carol").await?;
    assert_eq!(sharing_flag(&late, a_peer), Some(true), "the active share is missing from the snapshot");

    a.send(ClientMessage::StopScreenShare).await?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let later = TestClient::register(&server, "dave").await?;
    assert_eq!(sharing_flag(&later, a_peer), Some(false), "a stopped share is still reported");
    Ok(())
}

fn stopped_for(peer: u32) -> impl FnMut(&ServerMessage) -> Option<()> {
    move |m| match m {
        ServerMessage::ScreenShareStopped { peer_id, .. } if *peer_id == peer => Some(()),
        _ => None,
    }
}

/// Leaving the voice channel ends the share for everyone watching.
#[tokio::test]
async fn leaving_voice_stops_the_share_for_viewers() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let (a, mut b, _) = streamer_and_viewer(&server).await?;

    a.send(ClientMessage::LeaveVoice).await?;
    b.expect_control(WAIT, stopped_for(a.session.session_peer_id)).await?;
    Ok(())
}

/// A dropped connection ends the share for everyone watching, instead of leaving a dead player.
#[tokio::test]
async fn disconnect_stops_the_share_for_viewers() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let (a, mut b, _) = streamer_and_viewer(&server).await?;
    let a_peer = a.session.session_peer_id;

    a.session.connection.close(0u32.into(), b"gone");
    b.expect_control(Duration::from_secs(20), stopped_for(a_peer)).await?;
    Ok(())
}

/// Viewers are told why a share ended: stopped, left the room, or the connection dropped.
fn stopped_with_reason(peer: u32) -> impl FnMut(&ServerMessage) -> Option<ShareEndReason> {
    move |m| match m {
        ServerMessage::ScreenShareStopped { peer_id, reason } if *peer_id == peer => Some(*reason),
        _ => None,
    }
}

#[tokio::test]
async fn share_end_reason_stopped_by_the_sharer() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let (a, mut b, _) = streamer_and_viewer(&server).await?;
    a.send(ClientMessage::StopScreenShare).await?;
    let reason = b.expect_control(WAIT, stopped_with_reason(a.session.session_peer_id)).await?;
    assert_eq!(reason, ShareEndReason::Stopped);
    Ok(())
}

#[tokio::test]
async fn share_end_reason_left_the_room() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let (a, mut b, _) = streamer_and_viewer(&server).await?;
    a.send(ClientMessage::LeaveVoice).await?;
    let reason = b.expect_control(WAIT, stopped_with_reason(a.session.session_peer_id)).await?;
    assert_eq!(reason, ShareEndReason::Left);
    Ok(())
}

#[tokio::test]
async fn share_end_reason_connection_dropped() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let (a, mut b, _) = streamer_and_viewer(&server).await?;
    let a_peer = a.session.session_peer_id;
    a.session.connection.close(0u32.into(), b"gone");
    let reason = b.expect_control(Duration::from_secs(20), stopped_with_reason(a_peer)).await?;
    assert_eq!(reason, ShareEndReason::Disconnected);
    Ok(())
}

#[tokio::test]
async fn share_end_reason_room_deleted() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let (a, mut b, voice_short) = streamer_and_viewer(&server).await?;
    let room = a.session.channels.iter().find(|c| c.short_id == voice_short).expect("voice room").id;
    a.api.delete_channel(room).await?;
    let reason = b.expect_control(WAIT, stopped_with_reason(a.session.session_peer_id)).await?;
    assert_eq!(reason, ShareEndReason::RoomClosed);
    Ok(())
}

/// Open a key frame stream that sends its header and then stalls; true when the server stopped it
/// quickly (it refused the stream before reading the body).
async fn keyframe_stream_is_stopped(sender: &TestClient, voice_short: u32) -> anyhow::Result<bool> {
    let header = MediaHeader::new_video_key(voice_short, sender.session.session_peer_id, 0, 1000, 9, false);
    let mut uni = sender.session.connection.open_uni().await?;
    uni.write_all(&header.to_bytes()).await?;
    uni.write_all(&[7u8; 100]).await?; // never finished
    Ok(matches!(tokio::time::timeout(Duration::from_secs(2), uni.stopped()).await, Ok(Ok(Some(_)))))
}

/// A key frame stream is only read when its sender shares a screen that somebody watches: others
/// are stopped after the header, so a stalled or huge body is never buffered.
#[tokio::test]
async fn keyframe_streams_of_a_non_sharer_are_stopped_unread() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let mut a = TestClient::register(&server, "alice").await?;
    let mut b = TestClient::register(&server, "bob").await?;
    let (_, voice_short) = a.join_voice().await?;
    b.join_voice().await?;

    assert!(keyframe_stream_is_stopped(&a, voice_short).await?, "a non-sharer's key frame stream was read");
    let deadline = Instant::now() + Duration::from_millis(300);
    while Instant::now() < deadline {
        if let Ok(SessionEvent::UniStream { .. }) = b.next_event(Duration::from_millis(50)).await {
            panic!("a key frame was forwarded to the viewer");
        }
    }
    Ok(())
}

#[tokio::test]
async fn keyframe_streams_of_a_sharer_without_viewers_are_stopped_unread() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let mut a = TestClient::register(&server, "alice").await?;
    let mut b = TestClient::register(&server, "bob").await?;
    let (_, voice_short) = a.join_voice().await?;
    b.join_voice().await?;
    a.send(ClientMessage::StartScreenShare { epoch: 0, codec: VideoCodec::H264, width: 1280, height: 720, fps: 30 }).await?;
    tokio::time::sleep(Duration::from_millis(200)).await;

    assert!(keyframe_stream_is_stopped(&a, voice_short).await?, "a keyframe stream nobody watches was read");
    Ok(())
}
