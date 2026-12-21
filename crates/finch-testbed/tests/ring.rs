//! Calls that ring: who hears them, how each one ends, and what the caller is told.
use std::time::Duration;

use finch_protocol::activities::RingStatus;
use finch_protocol::models::{ChannelType, UserStatus};
use finch_protocol::{ClientMessage, ServerMessage};
use finch_testbed::client::TestClient;
use finch_testbed::server::TestServer;
use uuid::Uuid;

const WAIT: Duration = Duration::from_secs(3);
const QUIET: Duration = Duration::from_millis(300);

struct Call {
    id: Uuid,
    from: Uuid,
    room: Uuid,
    ringtone: String,
}

async fn incoming(client: &mut TestClient) -> anyhow::Result<Call> {
    client.expect_control(WAIT, |message| match message {
        ServerMessage::IncomingRing { ring_id, from_user_id, channel_id, ringtone, .. } =>
            Some(Call { id: *ring_id, from: *from_user_id, room: *channel_id, ringtone: ringtone.clone() }),
        _ => None,
    }).await
}

async fn status(client: &mut TestClient) -> anyhow::Result<RingStatus> {
    client.expect_control(WAIT, |message| match message {
        ServerMessage::RingChanged { status, .. } => Some(*status),
        _ => None,
    }).await
}

async fn refusal(client: &mut TestClient) -> anyhow::Result<u16> {
    client.expect_control(WAIT, |message| match message {
        ServerMessage::Error { code, .. } => Some(*code),
        _ => None,
    }).await
}

async fn ring(caller: &TestClient, callee: &TestClient) -> anyhow::Result<()> {
    caller.send(ClientMessage::RingUser { user_id: callee.session.user_id, ringtone: "cuckoo".into() }).await
}

/// Alice sits in the voice room; Bob and Carol are only online.
async fn people() -> anyhow::Result<(TestServer, TestClient, TestClient, TestClient)> {
    let server = TestServer::start().await?;
    let mut alice = TestClient::register(&server, "alice").await?;
    let bob = TestClient::register(&server, "bob").await?;
    let carol = TestClient::register(&server, "carol").await?;
    alice.join_voice().await?;
    Ok((server, alice, bob, carol))
}

#[tokio::test]
async fn an_answered_call_carries_the_callers_melody_and_room() -> anyhow::Result<()> {
    let (_server, mut alice, mut bob, mut carol) = people().await?;
    ring(&alice, &bob).await?;
    assert_eq!(status(&mut alice).await?, RingStatus::Ringing);
    let call = incoming(&mut bob).await?;
    assert_eq!((call.from, call.room, call.ringtone.as_str()), (alice.session.user_id, alice.channel(ChannelType::Voice).0, "cuckoo"));
    carol.expect_no_control(QUIET, |message| matches!(message, ServerMessage::IncomingRing { .. })).await?;
    // Only the person called can answer.
    carol.send(ClientMessage::AnswerRing { ring_id: call.id, accept: true }).await?;
    alice.expect_no_control(QUIET, |message| matches!(message, ServerMessage::RingChanged { .. })).await?;
    bob.send(ClientMessage::AnswerRing { ring_id: call.id, accept: true }).await?;
    assert_eq!(status(&mut alice).await?, RingStatus::Accepted);
    assert_eq!(status(&mut bob).await?, RingStatus::Accepted);
    Ok(())
}

#[tokio::test]
async fn declining_and_hanging_up_reach_the_other_side() -> anyhow::Result<()> {
    let (_server, mut alice, mut bob, _carol) = people().await?;
    ring(&alice, &bob).await?;
    status(&mut alice).await?;
    let call = incoming(&mut bob).await?;
    bob.send(ClientMessage::AnswerRing { ring_id: call.id, accept: false }).await?;
    assert_eq!(status(&mut alice).await?, RingStatus::Declined);
    assert_eq!(status(&mut bob).await?, RingStatus::Declined);

    ring(&alice, &bob).await?;
    status(&mut alice).await?;
    let call = incoming(&mut bob).await?;
    // The person called cannot cancel in the caller's name.
    bob.send(ClientMessage::CancelRing { ring_id: call.id }).await?;
    alice.expect_no_control(QUIET, |message| matches!(message, ServerMessage::RingChanged { .. })).await?;
    alice.send(ClientMessage::CancelRing { ring_id: call.id }).await?;
    assert_eq!(status(&mut bob).await?, RingStatus::Cancelled);

    ring(&alice, &bob).await?;
    incoming(&mut bob).await?;
    alice.send(ClientMessage::LeaveVoice).await?;
    assert_eq!(status(&mut bob).await?, RingStatus::Cancelled, "a call without its room is over");
    Ok(())
}

#[tokio::test]
async fn coming_to_the_room_answers_the_call() -> anyhow::Result<()> {
    let (_server, mut alice, mut bob, _carol) = people().await?;
    ring(&alice, &bob).await?;
    status(&mut alice).await?;
    incoming(&mut bob).await?;
    bob.join_voice().await?;
    assert_eq!(status(&mut alice).await?, RingStatus::Accepted);
    ring(&alice, &bob).await?;
    assert_eq!(refusal(&mut alice).await?, 400, "they are already here");
    Ok(())
}

#[tokio::test]
async fn busy_do_not_disturb_and_offline_are_told_to_the_caller_only() -> anyhow::Result<()> {
    let (server, mut alice, mut bob, mut carol) = people().await?;
    carol.join_voice().await?;
    ring(&alice, &bob).await?;
    status(&mut alice).await?;
    let first = incoming(&mut bob).await?;
    ring(&carol, &bob).await?;
    assert_eq!(status(&mut carol).await?, RingStatus::Busy);
    alice.send(ClientMessage::CancelRing { ring_id: first.id }).await?;
    status(&mut alice).await?;

    let quiet = bob.session.user_id;
    bob.send(ClientMessage::SetStatus { status: UserStatus::DoNotDisturb, text: None }).await?;
    alice.expect_control(WAIT, |message| match message {
        ServerMessage::PresenceUpdate { user_id, status: UserStatus::DoNotDisturb, .. } if *user_id == quiet => Some(()),
        _ => None,
    }).await?;
    ring(&alice, &bob).await?;
    assert_eq!(status(&mut alice).await?, RingStatus::DoNotDisturb);
    bob.expect_no_control(QUIET, |message| matches!(message, ServerMessage::IncomingRing { .. })).await?;

    let mut dave = TestClient::register(&server, "dave").await?;
    ring(&alice, &dave).await?;
    assert_eq!(status(&mut alice).await?, RingStatus::Ringing);
    incoming(&mut dave).await?;
    dave.session.connection.close(0u32.into(), b"gone");
    assert_eq!(status(&mut alice).await?, RingStatus::Offline);
    alice.send(ClientMessage::RingUser { user_id: Uuid::new_v4(), ringtone: String::new() }).await?;
    assert_eq!(status(&mut alice).await?, RingStatus::Offline);
    Ok(())
}

#[tokio::test]
async fn a_caller_needs_a_room_and_cannot_pester() -> anyhow::Result<()> {
    let (_server, mut alice, mut bob, carol) = people().await?;
    ring(&bob, &carol).await?;
    assert_eq!(refusal(&mut bob).await?, 400);
    ring(&alice, &alice).await?;
    assert_eq!(refusal(&mut alice).await?, 400);
    for _ in 0..4 {
        ring(&alice, &bob).await?;
        assert_eq!(status(&mut alice).await?, RingStatus::Ringing);
        let call = incoming(&mut bob).await?;
        bob.send(ClientMessage::AnswerRing { ring_id: call.id, accept: false }).await?;
        assert_eq!(status(&mut alice).await?, RingStatus::Declined);
    }
    ring(&alice, &bob).await?;
    assert_eq!(refusal(&mut alice).await?, 429);
    Ok(())
}

#[tokio::test]
async fn an_unanswered_call_ends_by_itself() -> anyhow::Result<()> {
    let (_server, mut alice, mut bob, _carol) = people().await?;
    ring(&alice, &bob).await?;
    status(&mut alice).await?;
    let ended = alice.expect_control(finch_server::ring::RING_TIMEOUT + WAIT, |message| match message {
        ServerMessage::RingChanged { status, .. } => Some(*status),
        _ => None,
    }).await?;
    assert_eq!(ended, RingStatus::NoAnswer);
    assert_eq!(status(&mut bob).await?, RingStatus::NoAnswer);
    Ok(())
}
