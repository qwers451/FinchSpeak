//! Activities of a voice room: chess, the wheel of fortune and "Guess the melody". One at a time per room.
//! The state lives with the room and disappears with it; clients only draw what they are sent.

mod chess;
mod double;
mod clock;
mod melody;
mod wheel;

use std::time::{Duration, Instant};

use finch_protocol::activities::{ActivityCommand, ActivityKind, RoomActivity, RoomActivityState, WheelState};
use finch_protocol::messages::ServerMessage;
use rand_core::RngCore;
use uuid::Uuid;

use crate::error::ServerError;
use crate::music::queue::now_ms;
use crate::permissions::{self, Permission};
use crate::session::SessionManager;

const COMMANDS_PER_WINDOW: usize = 40;
const COMMAND_WINDOW: Duration = Duration::from_secs(10);

/// A random index below `len` (0 when there is nothing to choose from).
fn random_below(len: usize) -> usize {
    if len == 0 { 0 } else { (rand_core::OsRng.next_u64() % len as u64) as usize }
}

enum Game {
    Double(Box<double::Game>),
    Chess(Box<chess::ChessGame>),
    Wheel(WheelState),
    Melody(melody::MelodyGame),
}

struct Active {
    id: Uuid,
    started_by: Uuid,
    game: Game,
}

/// The activity slot of a voice room.
#[derive(Default)]
pub struct RoomActivities {
    active: Option<Active>,
    /// Ends a melody phase or a chess turn.
    timer: Option<tokio::task::AbortHandle>,
    /// Bumped with every change, so a timer that fires late does nothing.
    revision: u64,
}

impl RoomActivities {
    fn cancel_timer(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        if let Some(timer) = self.timer.take() {
            timer.abort();
        }
    }

    /// Everybody left the room.
    pub fn clear(&mut self) {
        self.cancel_timer();
        self.active = None;
    }

    fn state(&self, viewer: Uuid) -> Option<RoomActivityState> {
        self.active.as_ref().map(|active| RoomActivityState {
            activity_id: active.id,
            started_by: active.started_by,
            activity: match &active.game {
                Game::Double(game) => RoomActivity::Double { view: game.view(viewer) },
                Game::Chess(game) => RoomActivity::Chess(game.state()),
                Game::Wheel(wheel) => RoomActivity::Wheel(wheel.clone()),
                Game::Melody(game) => RoomActivity::Melody(game.state()),
            },
        })
    }
}

impl Drop for RoomActivities {
    fn drop(&mut self) {
        self.cancel_timer();
    }
}

impl Active {
    fn chess(&mut self) -> Result<&mut chess::ChessGame, ServerError> {
        match &mut self.game {
            Game::Chess(game) => Ok(game),
            _ => Err(no_activity()),
        }
    }

    fn wheel(&mut self) -> Result<&mut WheelState, ServerError> {
        match &mut self.game {
            Game::Wheel(wheel) => Ok(wheel),
            _ => Err(no_activity()),
        }
    }

    fn melody(&mut self) -> Result<&mut melody::MelodyGame, ServerError> {
        match &mut self.game {
            Game::Melody(game) => Ok(game),
            _ => Err(no_activity()),
        }
    }

    /// A game that runs is closed by who started it, a player or a moderator, or by anybody once the
    /// starter has left; one that has ended (or not begun) by anybody.
    fn may_close(&self, user: Uuid, staff: bool, room: &[Uuid], now: u64) -> bool {
        let (running, player) = match &self.game {
            Game::Double(_) => (true, false),
            Game::Chess(game) => (game.in_progress(), game.is_player(user)),
            Game::Wheel(wheel) => (wheel::spinning(wheel, now), false),
            Game::Melody(game) => (game.in_progress(), false),
        };
        !running || staff || player || user == self.started_by || !room.contains(&self.started_by)
    }
}

fn no_activity() -> ServerError {
    ServerError::BadRequest("This activity is not running".into())
}

/// The people in a room, each once.
fn people_in(sessions: &SessionManager, short: u32) -> Vec<Uuid> {
    let mut people: Vec<_> = sessions
        .sessions
        .iter()
        .filter(|session| session.current_voice_channel == Some(short))
        .map(|session| session.user_id)
        .collect();
    people.sort();
    people.dedup();
    people
}

/// Run a command of `peer_id` for the activity of their voice room and tell the room.
pub async fn command(sessions: &SessionManager, peer_id: u32, command: ActivityCommand) -> Result<(), ServerError> {
    let (user, short, staff) = {
        let session = sessions.sessions.get(&peer_id).ok_or(ServerError::Unauthorized)?;
        let short = session
            .current_voice_channel
            .ok_or_else(|| ServerError::BadRequest("Join a voice room first".into()))?;
        (session.user_id, short, permissions::allows(&session.role, Permission::ModerateVoice))
    };
    sessions
        .allow_action(user, "room_activity", COMMANDS_PER_WINDOW, COMMAND_WINDOW)
        .map_err(ServerError::TooManyRequests)?;
    if matches!(&command, ActivityCommand::Double {
        action: finch_protocol::activities::DoubleAction::Start | finch_protocol::activities::DoubleAction::Preview { .. }, ..
    }) {
        sessions.doubles.get().ok_or_else(no_activity)?.available().await?;
    }
    // One command at a time: the room receives the states in the order they were made.
    let _order = sessions.activity_order.lock().await;
    let tracks = if matches!(command, ActivityCommand::MelodyStart { .. }) {
        let music = sessions.music.get().ok_or_else(|| ServerError::NotFound("Music is disabled".into()))?;
        music.require_enabled()?;
        music.library().await?
    } else {
        Vec::new()
    };
    let people = people_in(sessions, short);
    let starts_melody = matches!(command, ActivityCommand::MelodyStart { .. });
    {
        let mut room = sessions
            .voice_rooms
            .get_mut(&short)
            .ok_or_else(|| ServerError::NotFound("Voice room not found".into()))?;
        // They may have left while the library was read; an empty room must not keep a game.
        if !room.participants.contains(&peer_id) {
            return Err(ServerError::Forbidden);
        }
        apply(&mut room.activities, command, user, staff, &people, tracks, now_ms())?;
    }
    if starts_melody && let Some(music) = sessions.music.get() {
        music.pause_for_activity(sessions, short).await;
    }
    publish(sessions, short).await;
    arm_timer(sessions, short);
    Ok(())
}

fn apply(
    slot: &mut RoomActivities,
    command: ActivityCommand,
    user: Uuid,
    staff: bool,
    people: &[Uuid],
    tracks: Vec<finch_protocol::models::MusicTrack>,
    now: u64,
) -> Result<(), ServerError> {
    if let ActivityCommand::Start { activity } = command {
        if slot.active.is_some() {
            return Err(ServerError::BadRequest("Another activity is already running".into()));
        }
        let game = match activity {
            ActivityKind::Double => Game::Double(Box::new(double::Game::new())),
            ActivityKind::Chess => Game::Chess(Box::new(chess::ChessGame::new(user))),
            ActivityKind::Wheel => Game::Wheel(WheelState::default()),
            ActivityKind::Melody => Game::Melody(melody::MelodyGame::default()),
        };
        slot.active = Some(Active { id: Uuid::new_v4(), started_by: user, game });
        slot.cancel_timer();
        return Ok(());
    }
    let active = slot.active.as_mut().ok_or_else(no_activity)?;
    // A move can beat a delayed timer task into the lock, but never the deadline.
    let instant = Instant::now();
    if let Game::Chess(game) = &mut active.game && game.expire(instant) {
        slot.cancel_timer();
        return Ok(());
    }
    match command {
        ActivityCommand::Close => {
            if !active.may_close(user, staff, people, now) {
                return Err(ServerError::Forbidden);
            }
            slot.active = None;
        }
        ActivityCommand::Double { activity_id, round, action } => {
            let Game::Double(game) = &mut active.game else { return Err(no_activity()) };
            if activity_id != active.id { return Err(no_activity()); }
            game.act(user, user == active.started_by, people, round, action, now)?;
        }
        ActivityCommand::ChessSit { color } => active.chess()?.sit(user, color)?,
        ActivityCommand::ChessTime { base_seconds, increment_seconds } => {
            active.chess()?.time_control(user, base_seconds, increment_seconds)?;
        }
        ActivityCommand::ChessStand => active.chess()?.stand(user)?,
        ActivityCommand::ChessMove { uci } => active.chess()?.play(user, &uci)?,
        ActivityCommand::ChessResign => active.chess()?.resign(user)?,
        ActivityCommand::ChessDraw => active.chess()?.draw(user)?,
        ActivityCommand::ChessDeclineDraw => active.chess()?.decline_draw(user)?,
        ActivityCommand::ChessRematch => active.chess()?.rematch(user)?,
        ActivityCommand::WheelSet { options } => wheel::set_options(active.wheel()?, options, now)?,
        ActivityCommand::WheelSpin => wheel::spin(active.wheel()?, user, now)?,
        ActivityCommand::MelodyStart { rounds } => active.melody()?.start(tracks, rounds, now)?,
        ActivityCommand::MelodyAnswer { round, option } => {
            let game = active.melody()?;
            game.answer(user, round, option, now)?;
            if game.all_answered(people) {
                game.advance(now);
            }
        }
        ActivityCommand::Start { .. } => {}
    }
    if let Some(Active { game: Game::Chess(game), .. }) = &mut slot.active {
        game.update_clock(instant);
    }
    slot.cancel_timer();
    Ok(())
}

fn message(sessions: &SessionManager, short: u32, viewer: Uuid) -> Option<ServerMessage> {
    let channel_id = sessions.short_to_channel.get(&short).map(|channel| *channel)?;
    let state = sessions.voice_rooms.get(&short).map(|room| room.activities.state(viewer))?;
    Some(ServerMessage::RoomActivityChanged { channel_id, state, server_ms: now_ms() })
}

async fn publish(sessions: &SessionManager, short: u32) {
    let personal = sessions.voice_rooms.get(&short)
        .is_some_and(|r| matches!(r.activities.active.as_ref().map(|a| &a.game), Some(Game::Double(_))));
    if personal {
        let recipients: Vec<_> = sessions.sessions.iter().filter(|s| s.current_voice_channel == Some(short))
            .map(|s| (*s.key(), s.user_id)).collect();
        for (peer, user) in recipients {
            if let Some(msg) = message(sessions, short, user) { sessions.send_control_to_peer(peer, &msg); }
        }
    } else if let Some(message) = message(sessions, short, Uuid::nil()) {
        sessions.broadcast_voice(short, message, None).await;
    }
}

/// Tell someone who has just joined what the room is playing.
pub async fn send_state(sessions: &SessionManager, peer_id: u32) {
    let _order = sessions.activity_order.lock().await;
    let viewer = sessions.sessions.get(&peer_id).and_then(|s| Some((s.current_voice_channel?, s.user_id)));
    if let Some(message) = viewer.and_then(|(short, user)| message(sessions, short, user)) {
        sessions.send_control_to_peer(peer_id, &message);
    }
}

// The provider never runs under a room or ordering lock. Activity and request IDs
// fence responses from closed games, previous questions and expired turns.
fn dispatch(sessions: SessionManager, short: u32, activity: Uuid, job: double::Job) {
    tokio::spawn(async move {
        let Some(provider) = sessions.doubles.get() else { return };
        let pause = tokio::time::Instant::now() + Duration::from_millis(1100 + random_below(1500) as u64);
        let answer = provider.answer(job.messages).await.ok();
        if job.chat { tokio::time::sleep_until(pause).await; }
        let _order = sessions.activity_order.lock().await;
        {
            let Some(mut room) = sessions.voice_rooms.get_mut(&short) else { return };
            let Some(Active { id, game: Game::Double(game), .. }) = &mut room.activities.active else { return };
            if *id != activity || !game.complete(job.id, answer, now_ms()) { return; }
        }
        publish(&sessions, short).await;
        arm_timer(&sessions, short);
    });
}

/// Schedule one wakeup per deadline, without broadcasting clock ticks.
fn arm_timer(sessions: &SessionManager, short: u32) {
    let Some(mut room) = sessions.voice_rooms.get_mut(&short) else { return };
    let slot = &mut room.activities;
    if let Some(Active { id, game: Game::Double(game), .. }) = &mut slot.active {
        for job in std::mem::take(&mut game.jobs) { dispatch(sessions.clone(), short, *id, job); }
    }
    let Some(active) = &slot.active else { return };
    let Some(wait) = (match &active.game {
        Game::Double(game) => game.remaining(now_ms()).map(Duration::from_millis),
        Game::Chess(game) => game.remaining(),
        Game::Melody(game) => game.remaining(now_ms()).map(Duration::from_millis),
        Game::Wheel(_) => None,
    }) else { return };
    slot.cancel_timer();
    let revision = slot.revision;
    let sessions = sessions.clone();
    let timer = tokio::spawn(async move {
        tokio::time::sleep(wait).await;
        let _order = sessions.activity_order.lock().await;
        {
            let Some(mut room) = sessions.voice_rooms.get_mut(&short) else { return };
            let slot = &mut room.activities;
            if slot.revision != revision {
                return;
            }
            // This task is the timer: forget it, so that changing the slot does not abort it.
            slot.timer = None;
            let Some(active) = &mut slot.active else { return };
            match &mut active.game {
                Game::Chess(game) => { game.expire(Instant::now()); }
                Game::Double(game) => game.advance(now_ms()),
                Game::Melody(game) => game.advance(now_ms()),
                Game::Wheel(_) => return,
            }
        }
        publish(&sessions, short).await;
        arm_timer(&sessions, short);
    });
    slot.timer = Some(timer.abort_handle());
}
