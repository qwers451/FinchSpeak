//! The wheel of fortune: anybody edits the options and spins; the server picks the winner.

use finch_protocol::activities::{WheelSpin, WheelState};
use uuid::Uuid;

use super::random_below;
use crate::error::ServerError;

pub const MAX_OPTIONS: usize = 24;
pub const MAX_OPTION_CHARS: usize = 40;
pub const SPIN_MS: u64 = 5_000;

pub fn spinning(wheel: &WheelState, now: u64) -> bool {
    wheel.spin.as_ref().is_some_and(|spin| now < spin.at_server_ms.saturating_add(spin.duration_ms))
}

pub fn set_options(wheel: &mut WheelState, options: Vec<String>, now: u64) -> Result<(), ServerError> {
    if spinning(wheel, now) {
        return Err(ServerError::BadRequest("The wheel is still turning".into()));
    }
    let options: Vec<String> = options
        .into_iter()
        .map(|option| option.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(MAX_OPTION_CHARS).collect())
        .filter(|option: &String| !option.is_empty())
        .collect();
    if options.len() > MAX_OPTIONS {
        return Err(ServerError::BadRequest(format!("The wheel holds at most {MAX_OPTIONS} options")));
    }
    // The last winner belongs to the old set of options.
    *wheel = WheelState { options, spin: None };
    Ok(())
}

pub fn spin(wheel: &mut WheelState, by: Uuid, now: u64) -> Result<(), ServerError> {
    if spinning(wheel, now) {
        return Err(ServerError::BadRequest("The wheel is still turning".into()));
    }
    if wheel.options.len() < 2 {
        return Err(ServerError::BadRequest("Add at least two options".into()));
    }
    wheel.spin = Some(WheelSpin {
        spin_id: Uuid::new_v4(),
        index: random_below(wheel.options.len()) as u16,
        by,
        at_server_ms: now,
        duration_ms: SPIN_MS,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_cleaned_and_frozen_while_the_wheel_turns() {
        let mut wheel = WheelState::default();
        let me = Uuid::new_v4();
        set_options(&mut wheel, vec!["  pizza \n time ".into(), " ".into(), "x".repeat(100)], 0).unwrap();
        assert_eq!(wheel.options[0], "pizza time");
        assert_eq!(wheel.options.len(), 2);
        assert_eq!(wheel.options[1].len(), MAX_OPTION_CHARS);
        spin(&mut wheel, me, 1_000).unwrap();
        assert!((wheel.spin.as_ref().unwrap().index as usize) < 2);
        assert!(spin(&mut wheel, me, 1_000 + SPIN_MS - 1).is_err());
        assert!(set_options(&mut wheel, vec!["a".into()], 2_000).is_err());
        set_options(&mut wheel, vec!["a".into()], 1_000 + SPIN_MS).unwrap();
        assert_eq!(wheel.spin, None);
        assert!(spin(&mut wheel, me, 10_000).is_err(), "one option is not a choice");
        assert!(set_options(&mut wheel, vec!["a".into(); MAX_OPTIONS + 1], 10_000).is_err());
    }
}
