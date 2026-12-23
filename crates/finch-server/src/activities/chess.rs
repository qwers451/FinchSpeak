//! A chess game between two people of a voice room. The rules come from `cozy-chess`.

use cozy_chess::util::{display_san_move, display_uci_move, parse_uci_move};
use cozy_chess::{Board, Color, Move, Piece};
use finch_protocol::activities::{ChessColor, ChessEnd, ChessResult, ChessState};
use std::time::{Duration, Instant};
use uuid::Uuid;

use super::clock::Clock;

use crate::error::ServerError;

fn refuse<T>(message: &str) -> Result<T, ServerError> {
    Err(ServerError::BadRequest(message.into()))
}

#[derive(Default)]
pub struct ChessGame {
    white: Option<Uuid>,
    black: Option<Uuid>,
    board: Board,
    /// Every position so far, the current one last (for threefold repetition).
    positions: Vec<Board>,
    moves: Vec<String>,
    last: Option<String>,
    draw_offer: Option<ChessColor>,
    result: Option<ChessResult>,
    clock: Clock,
}

fn color(color: Color) -> ChessColor {
    match color {
        Color::White => ChessColor::White,
        Color::Black => ChessColor::Black,
    }
}

/// Neither side can ever mate: bare kings, one minor piece, or only bishops on one square colour.
fn insufficient_material(board: &Board) -> bool {
    let heavy = board.pieces(Piece::Pawn) | board.pieces(Piece::Rook) | board.pieces(Piece::Queen);
    if !heavy.is_empty() {
        return false;
    }
    let knights = board.pieces(Piece::Knight).len();
    let bishops = board.pieces(Piece::Bishop);
    if knights + bishops.len() <= 1 {
        return true;
    }
    let dark = (bishops & cozy_chess::BitBoard::DARK_SQUARES).len();
    knights == 0 && (dark == 0 || dark == bishops.len())
}

impl ChessGame {
    /// The person who starts the game sits down as White.
    pub fn new(starter: Uuid) -> Self {
        Self { white: Some(starter), positions: vec![Board::default()], ..Default::default() }
    }

    pub fn is_player(&self, user: Uuid) -> bool {
        self.side_of(user).is_some()
    }

    pub fn in_progress(&self) -> bool {
        self.result.is_none() && (!self.moves.is_empty() || self.remaining().is_some())
    }

    pub fn time_control(&mut self, user: Uuid, base: u16, increment: u8) -> Result<(), ServerError> {
        if !self.is_player(user) || (self.white.is_some() && self.black.is_some()) {
            return refuse("Choose the time before your opponent sits down");
        }
        if !matches!((base, increment), (0 | 60 | 180 | 300 | 600, 0) | (180, 2) | (300, 3) | (900, 10)) {
            return refuse("Invalid time control");
        }
        self.clock = Clock::new(base, increment);
        Ok(())
    }

    pub fn remaining(&self) -> Option<Duration> {
        self.clock.remaining(Instant::now())
    }

    pub fn update_clock(&mut self, now: Instant) {
        let running = self.white.is_some() && self.black.is_some() && self.result.is_none();
        self.clock.update(color(self.board.side_to_move()), running, now);
    }

    pub fn expire(&mut self, now: Instant) -> bool {
        let Some(loser) = self.clock.expire(now) else { return false };
        let other = !self.board.side_to_move();
        let pieces = self.board.colors(other) & !self.board.pieces(Piece::King);
        // A bare king can never deliver mate. A flag then ends the game in a draw.
        let winner = (!pieces.is_empty()).then_some(loser.other());
        let reason = if winner.is_some() { ChessEnd::Resignation } else { ChessEnd::InsufficientMaterial };
        self.result = Some(ChessResult { winner, reason });
        self.draw_offer = None;
        true
    }

    fn side_of(&self, user: Uuid) -> Option<ChessColor> {
        if self.white == Some(user) {
            Some(ChessColor::White)
        } else if self.black == Some(user) {
            Some(ChessColor::Black)
        } else {
            None
        }
    }

    fn seat(&mut self, side: ChessColor) -> &mut Option<Uuid> {
        match side {
            ChessColor::White => &mut self.white,
            ChessColor::Black => &mut self.black,
        }
    }

    /// The side of a player in a game that still runs.
    fn playing(&self, user: Uuid) -> Result<ChessColor, ServerError> {
        let Some(side) = self.side_of(user) else { return refuse("You are not playing") };
        if self.result.is_some() {
            return refuse("The game is over");
        }
        if self.white.is_none() || self.black.is_none() {
            return refuse("Wait for an opponent");
        }
        Ok(side)
    }

    pub fn sit(&mut self, user: Uuid, side: ChessColor) -> Result<(), ServerError> {
        if self.in_progress() {
            return refuse("The game has already started");
        }
        if self.clock.enabled() && self.result.is_some() {
            return refuse("The game is over");
        }
        if self.seat(side).is_some_and(|holder| holder != user) {
            return refuse("That seat is taken");
        }
        if let Some(old) = self.side_of(user) {
            *self.seat(old) = None;
        }
        self.reset();
        *self.seat(side) = Some(user);
        Ok(())
    }

    pub fn stand(&mut self, user: Uuid) -> Result<(), ServerError> {
        if self.in_progress() {
            return refuse("The game has already started");
        }
        if let Some(side) = self.side_of(user) {
            self.reset();
            *self.seat(side) = None;
        }
        Ok(())
    }

    /// A fresh board; the seats stay.
    fn reset(&mut self) {
        *self = Self {
            white: self.white,
            black: self.black,
            positions: vec![Board::default()],
            clock: self.clock.fresh(),
            ..Default::default()
        };
    }

    pub fn play(&mut self, user: Uuid, uci: &str) -> Result<(), ServerError> {
        let side = self.playing(user)?;
        if color(self.board.side_to_move()) != side {
            return refuse("It is not your turn");
        }
        let Ok(mv) = parse_uci_move(&self.board, uci) else { return refuse("Illegal move") };
        if !self.board.is_legal(mv) {
            return refuse("Illegal move");
        }
        let san = display_san_move(&self.board, mv).to_string();
        let uci = display_uci_move(&self.board, mv).to_string();
        self.board.play(mv);
        self.moves.push(san);
        self.last = Some(uci);
        self.positions.push(self.board.clone());
        // Moving instead of answering declines the opponent's offer.
        if self.draw_offer == Some(side.other()) {
            self.draw_offer = None;
        }
        self.result = self.outcome(side);
        Ok(())
    }

    /// How the position after `mover`'s move ends the game, if it does.
    fn outcome(&self, mover: ChessColor) -> Option<ChessResult> {
        let draw = |reason| Some(ChessResult { winner: None, reason });
        if !self.board.generate_moves(|_| true) {
            return if self.board.checkers().is_empty() {
                draw(ChessEnd::Stalemate)
            } else {
                Some(ChessResult { winner: Some(mover), reason: ChessEnd::Checkmate })
            };
        }
        if insufficient_material(&self.board) {
            return draw(ChessEnd::InsufficientMaterial);
        }
        if self.positions.iter().filter(|old| old.same_position(&self.board)).count() >= 3 {
            return draw(ChessEnd::Repetition);
        }
        if self.board.halfmove_clock() >= 100 {
            return draw(ChessEnd::FiftyMoves);
        }
        None
    }

    pub fn resign(&mut self, user: Uuid) -> Result<(), ServerError> {
        let side = self.playing(user)?;
        self.result = Some(ChessResult { winner: Some(side.other()), reason: ChessEnd::Resignation });
        Ok(())
    }

    pub fn draw(&mut self, user: Uuid) -> Result<(), ServerError> {
        let side = self.playing(user)?;
        if self.draw_offer == Some(side.other()) {
            self.result = Some(ChessResult { winner: None, reason: ChessEnd::Agreement });
            self.draw_offer = None;
        } else {
            self.draw_offer = Some(side);
        }
        Ok(())
    }

    pub fn decline_draw(&mut self, user: Uuid) -> Result<(), ServerError> {
        let side = self.playing(user)?;
        if self.draw_offer == Some(side.other()) {
            self.draw_offer = None;
        }
        Ok(())
    }

    pub fn rematch(&mut self, user: Uuid) -> Result<(), ServerError> {
        if self.side_of(user).is_none() {
            return refuse("You are not playing");
        }
        if self.result.is_none() {
            return refuse("The game is not over yet");
        }
        if self.clock.enabled() && let Some(side) = self.side_of(user)
            && self.clock.rematch != Some(side.other())
        {
            self.clock.rematch = Some(side);
            return Ok(());
        }
        std::mem::swap(&mut self.white, &mut self.black);
        self.reset();
        Ok(())
    }

    fn legal(&self) -> Vec<String> {
        if self.result.is_some() || self.white.is_none() || self.black.is_none() {
            return Vec::new();
        }
        let mut moves: Vec<Move> = Vec::new();
        self.board.generate_moves(|piece| {
            moves.extend(piece);
            false
        });
        moves.into_iter().map(|mv| display_uci_move(&self.board, mv).to_string()).collect()
    }

    pub fn state(&self) -> ChessState {
        ChessState {
            white: self.white,
            black: self.black,
            fen: self.board.to_string(),
            turn: color(self.board.side_to_move()),
            check: !self.board.checkers().is_empty(),
            legal: self.legal(),
            moves: self.moves.clone(),
            last: self.last.clone(),
            draw_offer: self.draw_offer,
            result: self.result.clone(),
            clock: Some(self.clock.snapshot()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game() -> (ChessGame, Uuid, Uuid) {
        let (white, black) = (Uuid::new_v4(), Uuid::new_v4());
        let mut game = ChessGame::new(white);
        game.sit(black, ChessColor::Black).unwrap();
        (game, white, black)
    }

    fn play(game: &mut ChessGame, white: Uuid, black: Uuid, moves: &[&str]) {
        for uci in moves {
            let player = if game.state().turn == ChessColor::White { white } else { black };
            game.play(player, uci).unwrap_or_else(|error| panic!("{uci}: {error}"));
        }
    }

    fn set(game: &mut ChessGame, fen: &str) {
        game.board = fen.parse().unwrap();
        game.positions = vec![game.board.clone()];
    }

    #[test]
    fn timed_game_has_a_fixed_deadline_and_a_confirmed_rematch() {
        let white = Uuid::new_v4();
        let black = Uuid::new_v4();
        let mut game = ChessGame::new(white);
        assert!(game.time_control(black, 180, 2).is_err());
        assert!(game.time_control(white, 1, 255).is_err());
        game.time_control(white, 180, 2).unwrap();
        let start = Instant::now();
        game.update_clock(start);
        assert_eq!(game.remaining(), None);
        game.sit(black, ChessColor::Black).unwrap();
        game.update_clock(start);
        assert!(game.stand(white).is_err());
        assert!(game.time_control(white, 60, 0).is_err());
        game.draw(black).unwrap();
        game.update_clock(start + Duration::from_secs(3));
        assert!(game.play(white, "a2a6").is_err());
        game.play(white, "e2e4").unwrap();
        game.update_clock(start + Duration::from_secs(7));
        assert_eq!(game.state().clock.unwrap().white_ms, 175_000);
        assert!(!game.expire(start + Duration::from_millis(186_999)));
        assert!(game.expire(start + Duration::from_secs(187)));
        let state = game.state();
        assert_eq!(state.result.unwrap().winner, Some(ChessColor::White));
        assert_eq!(state.clock.as_ref().unwrap().black_ms, 0);
        assert_eq!(state.clock.unwrap().flagged, Some(ChessColor::Black));
        assert!(state.legal.is_empty());
        assert!(game.play(black, "e7e5").is_err());
        assert!(game.sit(white, ChessColor::White).is_err());
        game.rematch(white).unwrap();
        game.rematch(white).unwrap();
        assert!(game.state().result.is_some());
        game.rematch(black).unwrap();
        assert_eq!(game.state().white, Some(black));
        let clock = game.state().clock.unwrap();
        assert_eq!((clock.white_ms, clock.black_ms), (180_000, 180_000));
        assert_eq!((clock.rematch, clock.flagged), (None, None));
    }

    #[test]
    fn flag_against_a_lone_king_is_a_draw() {
        let (mut game, _, _) = game();
        set(&mut game, "4k3/8/8/8/8/8/8/R3K3 w - - 0 1");
        let now = Instant::now();
        game.clock = Clock::new(60, 0);
        game.update_clock(now);
        assert!(game.expire(now + Duration::from_secs(60)));
        assert_eq!(game.state().result.unwrap().winner, None);
        assert_eq!(game.remaining(), None);
    }

    #[test]
    fn fools_mate_ends_the_game_for_black() {
        let (mut game, white, black) = game();
        assert_eq!(game.state().legal.len(), 20);
        play(&mut game, white, black, &["f2f3", "e7e5", "g2g4", "d8h4"]);
        let state = game.state();
        assert_eq!(state.result, Some(ChessResult { winner: Some(ChessColor::Black), reason: ChessEnd::Checkmate }));
        assert_eq!(state.moves, ["f3", "e5", "g4", "Qh4#"]);
        assert!(state.check && state.legal.is_empty());
        assert!(game.play(white, "a2a3").is_err());
    }

    #[test]
    fn only_the_player_to_move_may_move_and_only_legally() {
        let (mut game, white, black) = game();
        assert!(game.play(black, "e7e5").is_err());
        assert!(game.play(Uuid::new_v4(), "e2e4").is_err());
        assert!(game.play(white, "e2e5").is_err());
        assert!(game.play(white, "nonsense").is_err());
        game.play(white, "e2e4").unwrap();
        assert!(game.stand(white).is_err(), "nobody leaves a game that has started");
    }

    #[test]
    fn nobody_moves_before_both_seats_are_taken() {
        let white = Uuid::new_v4();
        let mut game = ChessGame::new(white);
        assert!(game.state().legal.is_empty());
        assert!(game.play(white, "e2e4").is_err());
        // One person never holds both seats.
        game.sit(white, ChessColor::Black).unwrap();
        assert_eq!((game.state().white, game.state().black), (None, Some(white)));
    }

    #[test]
    fn castling_en_passant_and_promotion_use_standard_notation() {
        let (mut game, white, black) = game();
        set(&mut game, "r3k2r/8/8/8/8/8/8/R3K2R w KQkq - 0 1");
        assert!(game.state().legal.contains(&"e1g1".to_string()));
        play(&mut game, white, black, &["e1g1", "e8c8"]);
        assert_eq!(game.state().moves, ["O-O", "O-O-O"]);
        set(&mut game, "4k3/P7/8/3pP3/8/8/8/4K3 w - d6 0 1");
        assert!(game.state().legal.contains(&"e5d6".to_string()));
        play(&mut game, white, black, &["a7a8q"]);
        assert_eq!(game.state().moves.last().unwrap(), "a8=Q+");
    }

    #[test]
    fn draws_are_recognised() {
        let reason = |game: &ChessGame| game.state().result.map(|result| (result.winner, result.reason));
        let (mut repeated, white, black) = game();
        play(&mut repeated, white, black, &["g1f3", "g8f6", "f3g1", "f6g8", "g1f3", "g8f6", "f3g1", "f6g8"]);
        assert_eq!(reason(&repeated), Some((None, ChessEnd::Repetition)));

        let (mut stalemate, white, black) = game();
        set(&mut stalemate, "7k/8/5KQ1/8/8/8/8/8 w - - 0 1");
        play(&mut stalemate, white, black, &["g6f7"]);
        assert_eq!(reason(&stalemate), Some((None, ChessEnd::Stalemate)));

        let (mut bare, white, black) = game();
        set(&mut bare, "4k3/8/8/8/8/8/3p4/4K3 w - - 0 1");
        play(&mut bare, white, black, &["e1d2"]);
        assert_eq!(reason(&bare), Some((None, ChessEnd::InsufficientMaterial)));

        let (mut slow, white, black) = game();
        set(&mut slow, "4k3/8/8/8/8/8/8/R3K3 w - - 99 80");
        play(&mut slow, white, black, &["a1a2"]);
        assert_eq!(reason(&slow), Some((None, ChessEnd::FiftyMoves)));
    }

    #[test]
    fn a_draw_needs_both_players_and_a_move_declines_it() {
        let (mut game, white, black) = game();
        game.draw(white).unwrap();
        game.draw(white).unwrap();
        assert_eq!(game.state().result, None, "offering twice is not accepting");
        play(&mut game, white, black, &["e2e4"]);
        assert_eq!(game.state().draw_offer, Some(ChessColor::White), "my own move keeps my offer");
        play(&mut game, white, black, &["e7e5"]);
        assert_eq!(game.state().draw_offer, None);
        game.draw(black).unwrap();
        game.draw(white).unwrap();
        assert_eq!(game.state().result.unwrap().reason, ChessEnd::Agreement);
    }

    #[test]
    fn a_rematch_swaps_the_colours() {
        let (mut game, white, black) = game();
        assert!(game.rematch(white).is_err());
        game.resign(white).unwrap();
        assert_eq!(game.state().result.unwrap().winner, Some(ChessColor::Black));
        assert!(game.rematch(Uuid::new_v4()).is_err());
        game.rematch(black).unwrap();
        let state = game.state();
        assert_eq!((state.white, state.black), (Some(black), Some(white)));
        assert!(state.moves.is_empty() && state.result.is_none());
    }
}
