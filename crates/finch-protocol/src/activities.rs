//! Calls that ring and the activities of a voice room (chess, the wheel of fortune, "Guess the melody").
//!
//! The server owns every activity: clients send [`ActivityCommand`]s and draw the state they receive.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::models::Playing;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DoubleAction {
    Configure { interview: bool, rounds: u8 },
    Ready { persona: Persona },
    Preview { persona: Persona },
    Leave,
    Start,
    Write { text: String },
    Pick { index: u8 },
    Ask { text: String },
    Reply { text: String, index: u8 },
    Guess { bot: bool },
    Vote { story: u8, step: u8 },
    Again,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Persona {
    pub style: u8,
    pub wit: u8,
    pub length: u8,
    pub grammar: u8,
    pub note: String,
}

/// What became of a call. `Ringing` is the only state that is not final.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RingStatus {
    Ringing,
    Accepted,
    Declined,
    /// Someone else is already calling them.
    Busy,
    DoNotDisturb,
    Offline,
    NoAnswer,
    /// The caller hung up or left the room.
    Cancelled,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    Chess,
    Double,
    Wheel,
    Melody,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ChessColor {
    White,
    Black,
}

impl ChessColor {
    pub fn other(self) -> Self {
        match self {
            Self::White => Self::Black,
            Self::Black => Self::White,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ActivityCommand {
    Start { activity: ActivityKind },
    Close,
    /// Take a seat (or change sides) before the first move.
    ChessSit { color: ChessColor },
    Double { activity_id: Uuid, round: u8, action: DoubleAction },
    ChessStand,
    ChessTime { base_seconds: u16, increment_seconds: u8 },
    /// A move in UCI notation: `e2e4`, `e7e8q`; castling is the king's move, `e1g1`.
    ChessMove { uci: String },
    ChessResign,
    /// Offer a draw, or accept the one the opponent offered.
    ChessDraw,
    ChessDeclineDraw,
    /// After the game: the same players with the colours swapped.
    ChessRematch,
    WheelSet { options: Vec<String> },
    WheelSpin,
    MelodyStart { rounds: u8 },
    MelodyAnswer { round: u8, option: u8 },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ChessEnd {
    Checkmate,
    Resignation,
    Stalemate,
    Repetition,
    FiftyMoves,
    InsufficientMaterial,
    Agreement,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChessResult {
    /// `None`: a draw.
    pub winner: Option<ChessColor>,
    pub reason: ChessEnd,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChessClock {
    pub base_seconds: u16,
    pub increment_seconds: u8,
    pub white_ms: u64,
    pub black_ms: u64,
    /// Estimated server wall time for display. The server adjudicates with a monotonic clock.
    pub deadline_ms: Option<u64>,
    /// A time forfeit uses the existing loss code for compatibility with older clients.
    pub flagged: Option<ChessColor>,
    pub rematch: Option<ChessColor>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChessState {
    pub white: Option<Uuid>,
    pub black: Option<Uuid>,
    pub fen: String,
    pub turn: ChessColor,
    pub check: bool,
    /// Every legal move in UCI notation; empty until both seats are taken and after the game.
    pub legal: Vec<String>,
    /// The moves so far in standard notation.
    pub moves: Vec<String>,
    /// The last move in UCI notation.
    pub last: Option<String>,
    pub draw_offer: Option<ChessColor>,
    pub result: Option<ChessResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock: Option<ChessClock>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WheelSpin {
    pub spin_id: Uuid,
    /// The winning option: an index into `options`, which cannot change while the wheel turns.
    pub index: u16,
    pub by: Uuid,
    pub at_server_ms: u64,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WheelState {
    pub options: Vec<String>,
    pub spin: Option<WheelSpin>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MelodyPhase {
    /// Nothing started yet.
    Lobby,
    /// The clip is being fetched; the round begins when this ends.
    Countdown,
    Playing,
    Reveal,
    Finished,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MelodyScore {
    pub user_id: Uuid,
    pub points: u32,
    /// They answered this round.
    pub answered: bool,
    /// What they answered; only told once the round is over.
    pub option: Option<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MelodyState {
    pub phase: MelodyPhase,
    /// 1-based; 0 in the lobby.
    pub round: u8,
    pub rounds: u8,
    pub options: Vec<String>,
    /// The right option; only told once the round is over.
    pub correct: Option<u8>,
    /// When the phase ends by the server clock (0 when it does not end by itself).
    pub ends_at_server_ms: u64,
    pub phase_ms: u64,
    /// What to play. The track carries no title, so a client cannot show it early.
    pub clip: Option<Playing>,
    pub scores: Vec<MelodyScore>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RoomActivity {
    Double { view: serde_json::Value },
    Chess(ChessState),
    Wheel(WheelState),
    Melody(MelodyState),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoomActivityState {
    pub activity_id: Uuid,
    pub started_by: Uuid,
    pub activity: RoomActivity,
}
