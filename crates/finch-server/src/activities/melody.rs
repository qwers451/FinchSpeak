//! "Guess the melody": clips of the server's music library, four answers each, faster answers score more.

use std::collections::HashSet;

use finch_protocol::activities::{MelodyPhase, MelodyScore, MelodyState};
use finch_protocol::models::{MusicTrack, Playing, QueueEntry};
use uuid::Uuid;

use super::random_below;
use crate::error::ServerError;

/// Time to fetch the clip before it plays.
pub const COUNTDOWN_MS: u64 = 5_000;
pub const PLAY_MS: u64 = 20_000;
/// The clip goes on while the answer is shown.
pub const REVEAL_MS: u64 = 6_000;
pub const OPTIONS: usize = 4;
pub const MAX_ROUNDS: u8 = 20;
/// A right answer is worth this much, plus up to as much again for speed.
const BASE_POINTS: u64 = 100;
const MIN_TRACK_MS: u64 = 10_000;

struct Round {
    track: MusicTrack,
    options: Vec<String>,
    correct: u8,
    start_ms: u64,
}

struct Score {
    user: Uuid,
    points: u32,
    /// Won this round; added to `points` with the answer, so a rising score never tells who was right.
    gained: u32,
    choice: Option<u8>,
}

pub struct MelodyGame {
    phase: MelodyPhase,
    rounds: Vec<Round>,
    /// Index into `rounds` of the round being played.
    index: usize,
    ends_at: u64,
    phase_ms: u64,
    clip: Option<Playing>,
    scores: Vec<Score>,
}

impl Default for MelodyGame {
    fn default() -> Self {
        Self { phase: MelodyPhase::Lobby, rounds: Vec::new(), index: 0, ends_at: 0, phase_ms: 0, clip: None, scores: Vec::new() }
    }
}

fn label(track: &MusicTrack) -> String {
    match &track.artist {
        Some(artist) => format!("{artist} — {}", track.title),
        None => track.title.clone(),
    }
}

fn shuffle<T>(items: &mut [T]) {
    for i in (1..items.len()).rev() {
        items.swap(i, random_below(i + 1));
    }
}

fn build_rounds(tracks: Vec<MusicTrack>, rounds: u8) -> Result<Vec<Round>, ServerError> {
    let mut labels = HashSet::new();
    let mut tracks: Vec<_> = tracks
        .into_iter()
        .filter(|track| track.duration_ms >= MIN_TRACK_MS && labels.insert(label(track).to_lowercase()))
        .collect();
    if tracks.len() < OPTIONS {
        return Err(ServerError::BadRequest(format!("Add at least {OPTIONS} tracks to the music library")));
    }
    shuffle(&mut tracks);
    let count = usize::from(rounds.clamp(1, MAX_ROUNDS)).min(tracks.len());
    Ok((0..count)
        .map(|index| {
            let track = tracks[index].clone();
            let mut wrong: Vec<_> = (0..tracks.len()).filter(|other| *other != index).collect();
            shuffle(&mut wrong);
            let mut options: Vec<_> = wrong.iter().take(OPTIONS - 1).map(|other| label(&tracks[*other])).collect();
            let correct = random_below(OPTIONS);
            options.insert(correct, label(&track));
            let latest = track.duration_ms.saturating_sub(PLAY_MS + REVEAL_MS);
            let start_ms = random_below(latest as usize + 1) as u64;
            Round { track, options, correct: correct as u8, start_ms }
        })
        .collect())
}

impl MelodyGame {
    pub fn in_progress(&self) -> bool {
        !matches!(self.phase, MelodyPhase::Lobby | MelodyPhase::Finished)
    }

    pub fn start(&mut self, tracks: Vec<MusicTrack>, rounds: u8, now: u64) -> Result<(), ServerError> {
        if self.in_progress() {
            return Err(ServerError::BadRequest("The game has already started".into()));
        }
        *self = Self { rounds: build_rounds(tracks, rounds)?, ..Default::default() };
        self.begin_round(now);
        Ok(())
    }

    fn enter(&mut self, phase: MelodyPhase, now: u64, length: u64) {
        self.phase = phase;
        self.phase_ms = length;
        self.ends_at = now + length;
    }

    fn begin_round(&mut self, now: u64) {
        for score in &mut self.scores {
            score.choice = None;
        }
        self.clip = self.rounds.get(self.index).map(|round| Playing {
            entry: QueueEntry {
                entry_id: Uuid::new_v4(),
                // Only what the player needs: no title, artist or uploader before the answer is out.
                track: MusicTrack {
                    title: String::new(),
                    artist: None,
                    uploader_id: Uuid::nil(),
                    created_at: 0,
                    ..round.track.clone()
                },
                added_by: Uuid::nil(),
            },
            position_ms: round.start_ms,
            at_server_ms: now,
            paused: true,
        });
        self.enter(MelodyPhase::Countdown, now, COUNTDOWN_MS);
    }

    /// The phase is over (its time ran out, or everybody has answered).
    pub fn advance(&mut self, now: u64) {
        match self.phase {
            MelodyPhase::Countdown => {
                if let Some(clip) = &mut self.clip {
                    clip.paused = false;
                    clip.at_server_ms = now;
                }
                self.enter(MelodyPhase::Playing, now, PLAY_MS);
            }
            MelodyPhase::Playing => {
                for score in &mut self.scores {
                    score.points += std::mem::take(&mut score.gained);
                }
                self.enter(MelodyPhase::Reveal, now, REVEAL_MS);
            }
            MelodyPhase::Reveal if self.index + 1 < self.rounds.len() => {
                self.index += 1;
                self.begin_round(now);
            }
            MelodyPhase::Reveal => {
                self.clip = None;
                self.phase = MelodyPhase::Finished;
                self.phase_ms = 0;
                self.ends_at = 0;
            }
            MelodyPhase::Lobby | MelodyPhase::Finished => {}
        }
    }

    /// Milliseconds until the phase ends by itself; `None` when it waits for somebody.
    pub fn remaining(&self, now: u64) -> Option<u64> {
        self.in_progress().then(|| self.ends_at.saturating_sub(now))
    }

    pub fn answer(&mut self, user: Uuid, round: u8, option: u8, now: u64) -> Result<(), ServerError> {
        if self.phase != MelodyPhase::Playing || usize::from(round) != self.index + 1 {
            return Err(ServerError::BadRequest("The round is over".into()));
        }
        if usize::from(option) >= OPTIONS {
            return Err(ServerError::BadRequest("Unknown answer".into()));
        }
        let correct = self.rounds[self.index].correct == option;
        let left = self.ends_at.saturating_sub(now).min(PLAY_MS);
        let score = match self.scores.iter_mut().position(|score| score.user == user) {
            Some(index) => &mut self.scores[index],
            None => {
                self.scores.push(Score { user, points: 0, gained: 0, choice: None });
                let last = self.scores.len() - 1;
                &mut self.scores[last]
            }
        };
        if score.choice.is_some() {
            return Err(ServerError::BadRequest("You have already answered".into()));
        }
        score.choice = Some(option);
        if correct {
            score.gained = (BASE_POINTS + BASE_POINTS * left / PLAY_MS) as u32;
        }
        Ok(())
    }

    /// Everybody of `room` has answered, so there is nothing left to wait for.
    pub fn all_answered(&self, room: &[Uuid]) -> bool {
        self.phase == MelodyPhase::Playing
            && !room.is_empty()
            && room.iter().all(|user| self.scores.iter().any(|score| score.user == *user && score.choice.is_some()))
    }

    pub fn state(&self) -> MelodyState {
        let revealed = self.phase == MelodyPhase::Reveal;
        let round = self.rounds.get(self.index).filter(|_| self.in_progress());
        let mut scores: Vec<_> = self
            .scores
            .iter()
            .map(|score| MelodyScore {
                user_id: score.user,
                points: score.points,
                answered: score.choice.is_some(),
                option: score.choice.filter(|_| revealed),
            })
            .collect();
        scores.sort_by_key(|score| std::cmp::Reverse(score.points));
        MelodyState {
            phase: self.phase,
            round: if self.rounds.is_empty() { 0 } else { self.index as u8 + 1 },
            rounds: self.rounds.len() as u8,
            // The options come with the clip, so nobody reads them during the countdown.
            options: round.filter(|_| self.phase != MelodyPhase::Countdown).map(|round| round.options.clone()).unwrap_or_default(),
            correct: round.filter(|_| revealed).map(|round| round.correct),
            ends_at_server_ms: self.ends_at,
            phase_ms: self.phase_ms,
            clip: self.clip.clone(),
            scores,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn library(count: usize) -> Vec<MusicTrack> {
        (0..count)
            .map(|index| MusicTrack {
                id: Uuid::new_v4(),
                uploader_id: Uuid::new_v4(),
                title: format!("Song {index}"),
                artist: (index % 2 == 0).then(|| "Band".to_string()),
                duration_ms: 180_000,
                size_bytes: 4,
                format: "mp3".into(),
                temporary: false,
                created_at: 7,
            })
            .collect()
    }

    fn playing(rounds: u8) -> MelodyGame {
        let mut game = MelodyGame::default();
        game.start(library(6), rounds, 0).unwrap();
        game.advance(COUNTDOWN_MS);
        game
    }

    #[test]
    fn a_game_needs_four_different_tracks() {
        assert!(MelodyGame::default().start(library(3), 5, 0).is_err());
        let mut same = library(1);
        same.extend(vec![same[0].clone(); 5]);
        assert!(MelodyGame::default().start(same, 5, 0).is_err());
        let mut game = MelodyGame::default();
        game.start(library(6), 200, 0).unwrap();
        assert_eq!(game.state().rounds, 6, "every track plays at most once");
        for round in &game.rounds {
            assert_eq!(round.options[usize::from(round.correct)], label(&round.track));
            assert_eq!(round.options.iter().collect::<HashSet<_>>().len(), OPTIONS);
            assert!(round.start_ms + PLAY_MS + REVEAL_MS <= round.track.duration_ms);
        }
    }

    #[test]
    fn the_answer_stays_secret_until_the_reveal() {
        let mut game = MelodyGame::default();
        game.start(library(6), 2, 0).unwrap();
        let state = game.state();
        assert!(state.options.is_empty() && state.correct.is_none());
        assert!(state.clip.as_ref().is_some_and(|clip| clip.paused));
        game.advance(COUNTDOWN_MS);
        let me = Uuid::new_v4();
        let right = game.rounds[0].correct;
        game.answer(me, 1, right, COUNTDOWN_MS).unwrap();
        let state = game.state();
        assert_eq!(state.options.len(), OPTIONS);
        assert_eq!(state.correct, None);
        let track = &state.clip.as_ref().unwrap().entry.track;
        assert!(track.title.is_empty() && track.artist.is_none() && track.uploader_id.is_nil());
        assert_eq!((state.scores[0].points, state.scores[0].option, state.scores[0].answered), (0, None, true));
        game.advance(COUNTDOWN_MS + 1);
        let state = game.state();
        assert_eq!(state.correct, Some(right));
        assert_eq!((state.scores[0].points, state.scores[0].option), (200, Some(right)));
    }

    #[test]
    fn faster_answers_score_more_and_each_person_answers_once() {
        let mut game = playing(1);
        let (fast, slow, wrong) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let right = game.rounds[0].correct;
        game.answer(fast, 1, right, COUNTDOWN_MS + PLAY_MS / 4).unwrap();
        game.answer(slow, 1, right, COUNTDOWN_MS + PLAY_MS).unwrap();
        assert!(!game.all_answered(&[fast, slow, wrong]));
        game.answer(wrong, 1, (right + 1) % 4, COUNTDOWN_MS).unwrap();
        assert!(game.all_answered(&[fast, slow, wrong]));
        assert!(game.answer(wrong, 1, right, COUNTDOWN_MS).is_err());
        assert!(game.answer(Uuid::new_v4(), 2, right, COUNTDOWN_MS).is_err());
        assert!(game.answer(Uuid::new_v4(), 1, 9, COUNTDOWN_MS).is_err());
        game.advance(30_000);
        let points: Vec<_> = game.state().scores.iter().map(|score| (score.user_id, score.points)).collect();
        assert_eq!(points, [(fast, 175), (slow, 100), (wrong, 0)]);
        assert!(game.answer(Uuid::new_v4(), 1, right, 30_000).is_err(), "the answer is already out");
    }

    #[test]
    fn rounds_follow_each_other_and_the_last_one_ends_the_game() {
        let mut game = playing(2);
        let first = game.state().clip.unwrap().entry.entry_id;
        game.advance(0);
        assert_eq!(game.state().clip.unwrap().entry.entry_id, first, "the clip goes on while the answer is shown");
        game.advance(0);
        assert_eq!((game.state().phase, game.state().round), (MelodyPhase::Countdown, 2));
        assert_ne!(game.state().clip.unwrap().entry.entry_id, first);
        for _ in 0..3 {
            game.advance(0);
        }
        let state = game.state();
        assert_eq!((state.phase, state.clip), (MelodyPhase::Finished, None));
        assert_eq!(game.remaining(0), None);
        game.start(library(4), 1, 0).unwrap();
        assert!(game.state().scores.is_empty());
    }
}
