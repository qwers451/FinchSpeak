//! # FinchSpeak Server Library
//!
//! Exposes server components for binaries and integration tests.

pub mod activities;
pub mod api;
pub mod audit;
pub mod backup;
pub mod cleanup;
pub mod chat;
pub mod config;
pub mod db;
pub mod health;
pub mod error;
pub mod https;
pub mod launch;
pub mod limits;
mod member_activity;
pub mod music;
pub mod permissions;
pub mod quic;
pub mod ring;
pub mod session;
pub mod settings;
pub mod secret_file;
pub mod sfu;
