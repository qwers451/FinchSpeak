//! Calls that ring: one person in a voice room rings another until they answer, decline or it times out.
//! Every end of a call goes through [`SessionManager::finish_rings`], so each is reported exactly once.

use std::time::Duration;

use finch_protocol::activities::RingStatus;
use finch_protocol::messages::ServerMessage;
use finch_protocol::CLIENT_LEVEL_1_8;
use uuid::Uuid;

use crate::error::ServerError;
use crate::session::SessionManager;

/// A call nobody answers ends after this long.
pub const RING_TIMEOUT: Duration = Duration::from_secs(30);
/// Melody used when the caller chose none, or one this server does not accept.
const DEFAULT_RINGTONE: &str = "finch";
const RINGTONE_MAX: usize = 64;
/// Calls one person may start, and calls they may make to the same person.
const RING_WINDOW: Duration = Duration::from_secs(60);
const RINGS_PER_CALLER: usize = 10;
const RINGS_PER_PAIR: usize = 4;

#[derive(Debug, Clone)]
pub struct Ring {
    pub id: Uuid,
    pub caller: Uuid,
    pub caller_peer: u32,
    pub callee: Uuid,
    /// The caller's room, where the call leads.
    pub room: u32,
}

/// The melody travels as an opaque name; anything unusual becomes the default.
fn clean_ringtone(ringtone: &str) -> String {
    let valid = !ringtone.is_empty()
        && ringtone.len() <= RINGTONE_MAX
        && ringtone.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':'));
    if valid { ringtone.to_string() } else { DEFAULT_RINGTONE.to_string() }
}

impl SessionManager {
    fn peers_of(&self, user: Uuid) -> Vec<(u32, u16)> {
        self.sessions
            .iter()
            .filter(|session| session.user_id == user)
            .map(|session| (session.peer_id, session.client_level))
            .collect()
    }

    /// End every call `matches` picks and tell both sides.
    pub fn finish_rings(&self, status: RingStatus, matches: impl Fn(&Ring) -> bool) {
        let ended: Vec<Ring> = {
            let mut rings = self.rings.lock().unwrap_or_else(|error| error.into_inner());
            let (ended, kept) = std::mem::take(&mut *rings).into_iter().partition(|ring| matches(ring));
            *rings = kept;
            ended
        };
        for ring in ended {
            let message = ServerMessage::RingChanged { ring_id: ring.id, user_id: ring.callee, status };
            self.send_control_to_peer(ring.caller_peer, &message);
            for (peer, _) in self.peers_of(ring.callee) {
                self.send_control_to_peer(peer, &message);
            }
        }
    }

    /// Start ringing `callee`. Refusals the caller should see as the outcome of the call (busy, do not
    /// disturb, offline) come back as a final [`ServerMessage::RingChanged`]; the rest are errors.
    pub fn ring_user(
        &self,
        peer_id: u32,
        caller: Uuid,
        caller_name: &str,
        callee: Uuid,
        ringtone: &str,
        do_not_disturb: bool,
    ) -> Result<(), ServerError> {
        let room = self
            .sessions
            .get(&peer_id)
            .and_then(|session| session.current_voice_channel)
            .ok_or_else(|| ServerError::BadRequest("Join a voice room first".into()))?;
        let channel_id = self
            .short_to_channel
            .get(&room)
            .map(|id| *id)
            .ok_or_else(|| ServerError::BadRequest("Unknown voice room".into()))?;
        if callee == caller {
            return Err(ServerError::BadRequest("You cannot call yourself".into()));
        }
        let in_room = self
            .sessions
            .iter()
            .any(|session| session.user_id == callee && session.current_voice_channel == Some(room));
        if in_room {
            return Err(ServerError::BadRequest("They are already in this room".into()));
        }
        self.allow_action(caller, "ring", RINGS_PER_CALLER, RING_WINDOW)
            .and_then(|()| self.allow_action(caller, &format!("ring:{callee}"), RINGS_PER_PAIR, RING_WINDOW))
            .map_err(ServerError::TooManyRequests)?;

        let id = Uuid::new_v4();
        let changed = |status| ServerMessage::RingChanged { ring_id: id, user_id: callee, status };
        let peers = self.peers_of(callee);
        if peers.is_empty() {
            self.send_control_to_peer(peer_id, &changed(RingStatus::Offline));
            return Ok(());
        }
        if do_not_disturb {
            self.send_control_to_peer(peer_id, &changed(RingStatus::DoNotDisturb));
            return Ok(());
        }
        let busy = {
            let mut rings = self.rings.lock().unwrap_or_else(|error| error.into_inner());
            let busy = rings.iter().any(|ring| ring.callee == callee);
            if !busy {
                rings.push(Ring { id, caller, caller_peer: peer_id, callee, room });
            }
            busy
        };
        if busy {
            self.send_control_to_peer(peer_id, &changed(RingStatus::Busy));
            return Ok(());
        }
        self.send_control_to_peer(peer_id, &changed(RingStatus::Ringing));
        for (peer, level) in peers {
            let call = if level >= CLIENT_LEVEL_1_8 {
                ServerMessage::IncomingRing {
                    ring_id: id,
                    from_user_id: caller,
                    from_name: caller_name.to_string(),
                    channel_id,
                    ringtone: clean_ringtone(ringtone),
                }
            } else {
                // An older client gets the silent card; joining the room answers the call.
                ServerMessage::FlockCall { from_user_id: caller, from_name: caller_name.to_string(), channel_id }
            };
            self.send_control_to_peer(peer, &call);
        }
        // The caller may have left while the call was being set up; then nobody else would end it.
        if self.sessions.get(&peer_id).and_then(|session| session.current_voice_channel) != Some(room) {
            self.finish_rings(RingStatus::Cancelled, |ring| ring.id == id);
            return Ok(());
        }
        let sessions = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(RING_TIMEOUT).await;
            sessions.finish_rings(RingStatus::NoAnswer, |ring| ring.id == id);
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unusual_ringtones_become_the_default() {
        assert_eq!(clean_ringtone("cuckoo"), "cuckoo");
        let sound = format!("sound:{}", Uuid::nil());
        assert_eq!(clean_ringtone(&sound), sound);
        for bad in ["", "../x", "a b", &"x".repeat(RINGTONE_MAX + 1)] {
            assert_eq!(clean_ringtone(bad), DEFAULT_RINGTONE);
        }
    }
}
