//! # FinchSpeak Protocol
//!
//! Shared types, message definitions, and serialization for the FinchSpeak protocol.
//!
//! This crate defines the wire format for communication between
//! the FinchSpeak client and server over QUIC.

pub mod activities;
pub mod codec;
pub mod transport;

/// First client release with negotiated activity and room music control messages.
pub const CLIENT_LEVEL_1_5: u16 = 150;

/// First client release with soundboard, voice messages, flock calls and the health panel.
pub const CLIENT_LEVEL_1_7: u16 = 170;
/// Live role updates and precise peer selection.
pub const CLIENT_LEVEL_1_8_3: u16 = 183;

/// First client release with calls that ring and room activities.
pub const CLIENT_LEVEL_1_9: u16 = 190;
pub const CLIENT_LEVEL_1_10: u16 = 200;
pub mod e2ee;
pub mod media;
pub mod messages;
pub mod models;

pub use codec::{decode_message, encode_message};
pub use e2ee::{
    decrypt_media_payload, encrypt_media_payload, E2eeError, E2EE_KEY_SIZE, E2EE_NONCE_SIZE,
    E2EE_TAG_SIZE,
};
pub use media::{MediaHeader, MediaType, MAX_DATAGRAM_PAYLOAD, MEDIA_HEADER_SIZE};
pub use messages::{ClientMessage, ServerMessage};
