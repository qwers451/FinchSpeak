//! Room activities over the wire: everybody in the room sees one state, and nobody outside it does.
use std::time::Duration;

use finch_protocol::activities::{
    ActivityCommand, ActivityKind, ChessColor, ChessEnd, MelodyPhase, MelodyState, RoomActivity, RoomActivityState,
};
use finch_protocol::messages::MusicCommand;
use finch_protocol::{ClientMessage, ServerMessage, CLIENT_LEVEL_1_9};
use finch_testbed::client::TestClient;
use finch_testbed::server::TestServer;
use uuid::Uuid;

const WAIT: Duration = Duration::from_secs(3);
const QUIET: Duration = Duration::from_millis(300);

async fn send(client: &TestClient, command: ActivityCommand) -> anyhow::Result<()> {
    client.send(ClientMessage::RoomActivityCommand { command }).await
}

async fn state(client: &mut TestClient) -> anyhow::Result<Option<RoomActivityState>> {
    client.expect_control(WAIT, |message| match message {
        ServerMessage::RoomActivityChanged { state, .. } => Some(state.clone()),
        _ => None,
    }).await
}

async fn refusal(client: &mut TestClient) -> anyhow::Result<u16> {
    client.expect_control(WAIT, |message| match message {
        ServerMessage::Error { code, .. } => Some(*code),
        _ => None,
    }).await
}

async fn melody(client: &mut TestClient, phase: MelodyPhase) -> anyhow::Result<MelodyState> {
    client.expect_control(Duration::from_secs(10), |message| match message {
        ServerMessage::RoomActivityChanged { state: Some(RoomActivityState { activity: RoomActivity::Melody(melody), .. }), .. }
            if melody.phase == phase => Some(melody.clone()),
        _ => None,
    }).await
}

/// Alice and Bob in one room (each has received its empty state), Carol outside.
async fn room() -> anyhow::Result<(TestServer, TestClient, TestClient, TestClient)> {
    let server = TestServer::start().await?;
    let _boss = TestClient::register(&server, "boss").await?;
    let mut alice = TestClient::register(&server, "alice").await?;
    let mut bob = TestClient::register(&server, "bob").await?;
    let carol = TestClient::register(&server, "carol").await?;
    alice.join_voice().await?;
    assert_eq!(state(&mut alice).await?, None);
    bob.join_voice().await?;
    assert_eq!(state(&mut bob).await?, None);
    Ok((server, alice, bob, carol))
}

#[tokio::test]
#[ignore = "runs a full minute of real time"]
async fn flag_fall_is_broadcast_even_if_neither_player_sends_another_command() -> anyhow::Result<()> {
    let (_server, mut alice, mut bob, _) = room().await?;
    send(&alice, ActivityCommand::Start { activity: ActivityKind::Chess }).await?;
    state(&mut alice).await?;
    send(&alice, ActivityCommand::ChessTime { base_seconds: 60, increment_seconds: 0 }).await?;
    state(&mut alice).await?;
    send(&bob, ActivityCommand::ChessSit { color: ChessColor::Black }).await?;
    state(&mut alice).await?;
    for client in [&mut alice, &mut bob] {
        let game = client.expect_control(Duration::from_secs(68), |message| match message {
            ServerMessage::RoomActivityChanged {
                state: Some(RoomActivityState { activity: RoomActivity::Chess(chess), .. }), ..
            } if chess.result.is_some() => Some(chess.clone()),
            _ => None,
        }).await?;
        assert_eq!(game.result.unwrap().winner, Some(ChessColor::Black));
        assert_eq!(game.clock.unwrap().flagged, Some(ChessColor::White));
        assert!(game.moves.is_empty() && game.legal.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn a_timed_game_shares_the_clock_and_freezes_it_on_resignation() -> anyhow::Result<()> {
    let (_server, mut alice, mut bob, _) = room().await?;
    for (by_alice, command) in [
        (true, ActivityCommand::Start { activity: ActivityKind::Chess }),
        (true, ActivityCommand::ChessTime { base_seconds: 180, increment_seconds: 2 }),
        (false, ActivityCommand::ChessSit { color: ChessColor::Black }),
        (true, ActivityCommand::ChessMove { uci: "e2e4".into() }),
        (false, ActivityCommand::ChessResign),
    ] {
        let moving = matches!(command, ActivityCommand::ChessMove { .. });
        let playing = moving || matches!(command, ActivityCommand::ChessSit { .. });
        send(if by_alice { &alice } else { &bob }, command).await?;
        let snapshot = state(&mut alice).await?.unwrap();
        assert_eq!(snapshot, state(&mut bob).await?.unwrap());
        let RoomActivity::Chess(game) = snapshot.activity else { panic!("missing chess game") };
        let clock = game.clock.unwrap();
        assert_eq!(clock.deadline_ms.is_some(), playing);
        if moving {
            assert_eq!(game.turn, ChessColor::Black);
            assert_eq!(clock.increment_seconds, 2);
            assert!(clock.white_ms <= 182_000 && clock.white_ms > 0);
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_chess_game_is_played_to_mate() -> anyhow::Result<()> {
    let (_server, mut alice, mut bob, mut carol) = room().await?;
    send(&alice, ActivityCommand::Start { activity: ActivityKind::Chess }).await?;
    state(&mut alice).await?;
    state(&mut bob).await?;
    send(&bob, ActivityCommand::Start { activity: ActivityKind::Wheel }).await?;
    assert_eq!(refusal(&mut bob).await?, 400, "one activity per room");
    send(&bob, ActivityCommand::ChessSit { color: ChessColor::Black }).await?;
    state(&mut alice).await?;
    state(&mut bob).await?;
    send(&bob, ActivityCommand::ChessMove { uci: "e7e5".into() }).await?;
    assert_eq!(refusal(&mut bob).await?, 400, "White begins");
    let mut last = None;
    for (index, uci) in ["f2f3", "e7e5", "g2g4", "d8h4"].into_iter().enumerate() {
        let player = if index % 2 == 0 { &alice } else { &bob };
        send(player, ActivityCommand::ChessMove { uci: uci.into() }).await?;
        last = state(&mut alice).await?;
        assert_eq!(state(&mut bob).await?, last, "both players see the same board");
    }
    let Some(RoomActivityState { activity: RoomActivity::Chess(chess), .. }) = last else { anyhow::bail!("no chess") };
    let result = chess.result.expect("the game is over");
    assert_eq!((result.winner, result.reason), (Some(ChessColor::Black), ChessEnd::Checkmate));
    carol.expect_no_control(QUIET, |message| matches!(message, ServerMessage::RoomActivityChanged { .. })).await?;
    // Somebody who comes later gets the board as it is.
    carol.join_voice().await?;
    assert!(matches!(state(&mut carol).await?, Some(RoomActivityState { activity: RoomActivity::Chess(board), .. }) if board.moves.len() == 4));
    Ok(())
}

#[tokio::test]
async fn only_some_people_may_close_a_running_game_and_an_empty_room_forgets_it() -> anyhow::Result<()> {
    let (_server, mut alice, bob, mut carol) = room().await?;
    carol.join_voice().await?;
    state(&mut carol).await?;
    send(&alice, ActivityCommand::Start { activity: ActivityKind::Chess }).await?;
    send(&alice, ActivityCommand::ChessSit { color: ChessColor::White }).await?;
    state(&mut alice).await?;
    state(&mut alice).await?;
    send(&bob, ActivityCommand::ChessSit { color: ChessColor::Black }).await?;
    state(&mut alice).await?;
    send(&alice, ActivityCommand::ChessMove { uci: "e2e4".into() }).await?;
    for _ in 0..4 {
        state(&mut carol).await?;
    }
    send(&carol, ActivityCommand::Close).await?;
    assert_eq!(refusal(&mut carol).await?, 403);
    for client in [&alice, &bob, &carol] {
        client.send(ClientMessage::LeaveVoice).await?;
    }
    carol.expect_no_control(QUIET, |_| false).await?;
    carol.join_voice().await?;
    assert_eq!(state(&mut carol).await?, None);
    Ok(())
}

#[tokio::test]
async fn the_wheel_picks_one_winner_for_everybody() -> anyhow::Result<()> {
    let (_server, mut alice, mut bob, carol) = room().await?;
    send(&alice, ActivityCommand::Start { activity: ActivityKind::Wheel }).await?;
    send(&bob, ActivityCommand::WheelSet { options: vec!["pizza".into(), "sushi".into(), "soup".into()] }).await?;
    send(&bob, ActivityCommand::WheelSpin).await?;
    let mut spins = Vec::new();
    for client in [&mut alice, &mut bob] {
        spins.push(client.expect_control(WAIT, |message| match message {
            ServerMessage::RoomActivityChanged { state: Some(RoomActivityState { activity: RoomActivity::Wheel(wheel), .. }), .. } => wheel.spin.clone(),
            _ => None,
        }).await?);
    }
    assert_eq!(spins[0], spins[1]);
    assert!(spins[0].index < 3);
    send(&alice, ActivityCommand::WheelSpin).await?;
    assert_eq!(refusal(&mut alice).await?, 400, "it is still turning");
    let mut carol = carol;
    send(&carol, ActivityCommand::WheelSpin).await?;
    assert_eq!(refusal(&mut carol).await?, 400, "carol is not in the room");
    Ok(())
}

#[tokio::test]
async fn guess_the_melody_plays_a_round_and_pauses_the_room_music() -> anyhow::Result<()> {
    let (_server, mut alice, mut bob, _carol) = room().await?;
    send(&alice, ActivityCommand::Start { activity: ActivityKind::Melody }).await?;
    state(&mut alice).await?;
    send(&alice, ActivityCommand::MelodyStart { rounds: 1 }).await?;
    assert_eq!(refusal(&mut alice).await?, 400, "the library is empty");

    let sound = include_bytes!("../../finch-audio/tests/fixtures/music/test.mp3");
    let mut titles = std::collections::HashMap::<Uuid, String>::new();
    for index in 0..4 {
        let title = format!("Song {index}");
        let track = alice.api.upload_music_track(sound.to_vec(), "song.mp3", &title, None, 60_000, true).await?;
        titles.insert(track.id, title);
    }
    let any = *titles.keys().next().expect("tracks");
    alice.send(ClientMessage::MusicCommand { command: MusicCommand::Enqueue { track_id: any } }).await?;
    send(&alice, ActivityCommand::MelodyStart { rounds: 1 }).await?;
    alice.expect_control(WAIT, |message| match message {
        ServerMessage::MusicState { state, .. } => state.playing.as_ref().is_some_and(|playing| playing.paused).then_some(()),
        _ => None,
    }).await?;

    let countdown = melody(&mut bob, MelodyPhase::Countdown).await?;
    assert!(countdown.options.is_empty());
    let round = melody(&mut bob, MelodyPhase::Playing).await?;
    assert_eq!((round.round, round.rounds, round.options.len(), round.correct), (1, 1, 4, None));
    let track = round.clip.expect("a clip").entry.track;
    assert!(track.title.is_empty());
    let right = round.options.iter().position(|option| *option == titles[&track.id]).expect("the answer is offered") as u8;
    send(&alice, ActivityCommand::MelodyAnswer { round: 1, option: right }).await?;
    send(&bob, ActivityCommand::MelodyAnswer { round: 1, option: (right + 1) % 4 }).await?;
    // Everybody has answered, so the answer comes at once and not after twenty seconds.
    let reveal = tokio::time::timeout(WAIT, melody(&mut bob, MelodyPhase::Reveal)).await??;
    assert_eq!(reveal.correct, Some(right));
    assert_eq!(reveal.scores[0].user_id, alice.session.user_id);
    assert!(reveal.scores[0].points > 100 && reveal.scores[1].points == 0);
    let end = melody(&mut bob, MelodyPhase::Finished).await?;
    assert_eq!((end.scores, end.clip), (reveal.scores.into_iter().map(|mut score| { score.option = None; score }).collect(), None));
    Ok(())
}

#[tokio::test]
async fn a_1_9_server_announces_calls_and_activities() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let alice = TestClient::register(&server, "alice").await?;
    let features = alice.api.server_state().await?.features;
    assert!(features.contains(&"ring".to_string()) && features.contains(&"room-activities".to_string()));
    let message = ServerMessage::RoomActivityChanged { channel_id: Uuid::nil(), state: None, server_ms: 0 };
    assert_eq!(message.minimum_client_level(), CLIENT_LEVEL_1_9);
    Ok(())
}
