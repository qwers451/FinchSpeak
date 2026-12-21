//! QUIC listener, connection lifecycle, signaling stream, and media routing.

use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock};

use anyhow::{Context, Result};
use bytes::{Bytes, BytesMut};
use quinn::crypto::rustls::QuicServerConfig;
use sqlx::SqlitePool;
use tokio::sync::mpsc;
use uuid::Uuid;

use finch_protocol::codec::{decode_message, encode_message};
use finch_protocol::media::{MediaHeader, MAX_KEYFRAME_BYTES, MEDIA_HEADER_SIZE};
use finch_protocol::activities::RingStatus;
use finch_protocol::messages::{ClientMessage, ServerMessage};
use finch_protocol::models::{
    AttachmentInfo, ChannelMapping, ShareEndReason, UserStatus,
};

use crate::api::auth::check_active_jwt;
use crate::error::ServerError;
use crate::health::TRAFFIC;
use crate::session::{ClientSession, SessionManager};
use crate::sfu::SfuRouter;

/// Generate a self-signed TLS certificate for the QUIC server.
pub fn generate_self_signed_cert() -> Result<(rustls::pki_types::CertificateDer<'static>, rustls::pki_types::PrivateKeyDer<'static>)> {
    let cert_params = rcgen::CertificateParams::new(vec!["localhost".to_string()])?;
    let key_pair = rcgen::KeyPair::generate()?;
    let cert = cert_params.self_signed(&key_pair)?;

    let cert_der = rustls::pki_types::CertificateDer::from(cert);
    let key_der = rustls::pki_types::PrivateKeyDer::try_from(key_pair.serialize_der())
        .map_err(|e| anyhow::anyhow!("failed to parse private key: {e}"))?;

    Ok((cert_der, key_der))
}

/// Load the server certificate and key from `dir` (`cert.der`, `key.der`), creating and
/// storing a new self-signed pair on first start so the TOFU fingerprint stays stable.
pub fn load_or_create_cert(
    dir: &std::path::Path,
) -> Result<(rustls::pki_types::CertificateDer<'static>, rustls::pki_types::PrivateKeyDer<'static>)> {
    let cert_path = dir.join("cert.der");
    let key_path = dir.join("key.der");

    if cert_path.exists() && key_path.exists() {
        let cert = std::fs::read(&cert_path).with_context(|| format!("Failed to read {cert_path:?}"))?;
        // Keys written by older versions may be world-readable; restrict them before use.
        if let Err(e) = crate::secret_file::tighten_permissions(&key_path) {
            tracing::warn!("Could not restrict permissions of {key_path:?}: {e}");
        }
        let key = std::fs::read(&key_path).with_context(|| format!("Failed to read {key_path:?}"))?;
        let key = rustls::pki_types::PrivateKeyDer::try_from(key)
            .map_err(|e| anyhow::anyhow!("failed to parse private key {key_path:?}: {e}"))?;
        return Ok((rustls::pki_types::CertificateDer::from(cert), key));
    }

    let (cert, key) = generate_self_signed_cert()?;
    std::fs::create_dir_all(dir).with_context(|| format!("Failed to create {dir:?}"))?;
    std::fs::write(&cert_path, cert.as_ref()).with_context(|| format!("Failed to write {cert_path:?}"))?;
    crate::secret_file::write_private(&key_path, key.secret_der())
        .with_context(|| format!("Failed to write {key_path:?}"))?;
    tracing::info!("Generated a new TLS certificate in {dir:?}");
    Ok((cert, key))
}

/// Build a quinn server config with a fresh self-signed certificate (tests).
pub fn make_server_config() -> Result<quinn::ServerConfig> {
    let (cert, key) = generate_self_signed_cert()?;
    make_server_config_with(cert, key)
}

/// Build a quinn server config with TLS 1.3 and transport settings.
pub fn make_server_config_with(
    cert: rustls::pki_types::CertificateDer<'static>,
    key: rustls::pki_types::PrivateKeyDer<'static>,
) -> Result<quinn::ServerConfig> {

    let mut tls_config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert.clone()], key)?;

    tls_config.alpn_protocols = vec![b"finchspeak/0.1".to_vec()];

    let quic_config = QuicServerConfig::try_from(tls_config)?;
    let mut server_config = quinn::ServerConfig::with_crypto(Arc::new(quic_config));

    let mut transport_config = quinn::TransportConfig::default();
    transport_config.max_idle_timeout(Some(std::time::Duration::from_secs(15).try_into()?));
    transport_config.keep_alive_interval(Some(std::time::Duration::from_secs(4)));
    transport_config.max_concurrent_bidi_streams(16u32.into());
    transport_config.max_concurrent_uni_streams(256u32.into());
    transport_config.datagram_receive_buffer_size(Some(2 * 1024 * 1024));
    transport_config.datagram_send_buffer_size(2 * 1024 * 1024);
    server_config.transport_config(Arc::new(transport_config));

    tracing::info!("TLS certificate fingerprint (SHA-256): {}", certificate_fingerprint(&cert));

    Ok(server_config)
}

/// SHA-256 fingerprint of a certificate as upper-case hex pairs separated by `:`.
///
/// This is the exact format clients pin (TOFU), shared by QUIC and the REST listener.
pub fn certificate_fingerprint(cert: &rustls::pki_types::CertificateDer<'_>) -> String {
    ring::digest::digest(&ring::digest::SHA256, cert.as_ref())
        .as_ref()
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// Run the QUIC server accept loop on an already bound endpoint.
pub async fn run_server(
    endpoint: quinn::Endpoint,
    pool: SqlitePool,
    sessions: SessionManager,
    jwt_secret: String,
) -> Result<()> {
    // Cache database channels into SessionManager
    sync_channels_from_db(&pool, &sessions).await?;

    let sfu = SfuRouter::new(sessions.clone());
    tracing::info!("QUIC server listening on {}", endpoint.local_addr()?);

    while let Some(incoming) = endpoint.accept().await {
        let pool = pool.clone();
        let sessions = sessions.clone();
        let sfu = sfu.clone();
        let jwt_secret = jwt_secret.clone();

        // Each handshake runs in its own task: a failed handshake must never stop the accept loop.
        tokio::spawn(async move {
            let remote = incoming.remote_address();
            let connection = match incoming.await {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!("QUIC handshake from {remote} failed: {e}");
                    return;
                }
            };
            tracing::info!("New QUIC connection from {remote}");
            if let Err(e) = handle_connection(connection, pool, sessions, sfu, jwt_secret).await {
                tracing::warn!("Connection from {remote} terminated: {e}");
            } else {
                tracing::info!("Connection from {remote} closed cleanly");
            }
        });
    }

    Ok(())
}

/// Synchronize channel IDs and short_ids from SQLite into the SessionManager.
pub async fn sync_channels_from_db(pool: &SqlitePool, sessions: &SessionManager) -> Result<()> {
    let rows = sqlx::query_as::<_, (String, i64)>("SELECT id, short_id FROM channels")
        .fetch_all(pool)
        .await?;

    for (id_str, short_id) in rows {
        if let Ok(uuid) = Uuid::parse_str(&id_str) {
            sessions.register_channel(uuid, short_id as u32);
        }
    }
    Ok(())
}

/// Send a final error on the control stream and wait (bounded) until the peer has it,
/// so the client sees the reason instead of a bare "connection lost".
async fn reject_and_flush(send_stream: &mut quinn::SendStream, err: &ServerMessage) {
    if let Ok(bytes) = encode_message(err)
        && send_stream.write_all(&bytes).await.is_ok()
    {
        let _ = send_stream.finish();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), send_stream.stopped()).await;
    }
}

/// Close code for a connection that did not sign in before the deadline.
pub const CLOSE_PREAUTH_TIMEOUT: u32 = 4001;
/// Close code for a connection refused because its address or the server already holds the
/// maximum number of unsigned connections.
pub const CLOSE_PREAUTH_REFUSED: u32 = 4002;

/// Handle a single authenticated QUIC connection.
pub async fn handle_connection(
    conn: quinn::Connection,
    pool: SqlitePool,
    sessions: SessionManager,
    sfu: SfuRouter,
    jwt_secret: String,
) -> Result<()> {
    // 0. Only a few unsigned connections per address and in total. The permit is returned at sign-in.
    let preauth = sessions.preauth();
    let Some(permit) = preauth.slots.try_acquire(conn.remote_address().ip()) else {
        conn.close(CLOSE_PREAUTH_REFUSED.into(), b"too many connections before sign-in");
        return Err(anyhow::anyhow!("Unsigned connection limit reached"));
    };

    // 1. + 2. The Control Stream and its Authenticate message must arrive within the sign-in deadline.
    let signing_in = async {
        let (mut send_stream, mut recv_stream) = conn.accept_bi().await?;
        let mut frame_buf = BytesMut::new();
        let mut read_buf = vec![0u8; 4096];

        let login = loop {
            let n = recv_stream
                .read(&mut read_buf)
                .await?
                .ok_or_else(|| anyhow::anyhow!("Stream closed before authentication"))?;

            frame_buf.extend_from_slice(&read_buf[..n]);

            match decode_message::<ClientMessage>(&mut frame_buf) {
                Ok(ClientMessage::Authenticate { token, supports_voice_extensions, client_level }) => break (token, supports_voice_extensions, client_level),
                Ok(_) => {
                    let err = ServerMessage::Error {
                        code: 401,
                        message: "First message must be Authenticate".to_string(),
                    };
                    reject_and_flush(&mut send_stream, &err).await;
                    return Err(anyhow::anyhow!("Unauthenticated first message"));
                }
                Err(finch_protocol::codec::CodecError::Incomplete { .. }) => continue,
                Err(e) => return Err(e.into()),
            }
        };
        Ok::<_, anyhow::Error>((send_stream, recv_stream, frame_buf, read_buf, login))
    };
    let (mut send_stream, mut recv_stream, mut frame_buf, mut read_buf, (token, supports_voice_extensions, client_level)) =
        match tokio::time::timeout(preauth.timeout, signing_in).await {
            Ok(result) => result?,
            Err(_) => {
                conn.close(CLOSE_PREAUTH_TIMEOUT.into(), b"sign-in timed out");
                return Err(anyhow::anyhow!("Sign-in timed out"));
            }
        };

    // 3. Verify JWT
    let claims = match check_active_jwt(&token, &jwt_secret, &pool).await {
        Ok(c) => c,
        Err(crate::api::auth::TokenProblem::Internal) => {
            // Not the token's fault: drop the connection without an auth verdict, so the client just retries.
            return Err(anyhow::anyhow!("Session lookup failed"));
        }
        Err(problem) => {
            let err = ServerMessage::Error {
                code: 401,
                message: problem.message().to_string(),
            };
            reject_and_flush(&mut send_stream, &err).await;
            return Err(anyhow::anyhow!("Invalid JWT token"));
        }
    };

    // Signed in: this connection no longer counts against the unsigned limits.
    drop(permit);

    let user_id = Uuid::parse_str(&claims.sub)?;
    let peer_id = sessions.allocate_peer_id();
    // What other people see next to this user: the display name, the login if there is none.
    let shown_name = sqlx::query_scalar::<_, String>("SELECT display_name FROM users WHERE id = ?")
        .bind(&claims.sub)
        .fetch_optional(&pool)
        .await?
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| claims.username.clone());

    // 4. Setup outbound channel for Control Stream messages
    let (control_tx, mut control_rx) = mpsc::channel::<ServerMessage>(128);

    // 5. Build Initial Server State
    let mut initial_state = crate::api::state::server_state(&pool, &sessions, Some(user_id), Some(user_id)).await?;
    let mut channel_mappings = Vec::new();
    for channel in &initial_state.channels {
        channel_mappings.push(ChannelMapping { id: channel.id, short_id: channel.short_id });
        sessions.register_channel(channel.id, channel.short_id);
    }

    // Register before the activity snapshot, so any subsequent change is queued after the snapshot.
    let session = ClientSession {
        token_id: claims.jti.clone(),
        peer_id,
        user_id,
        username: shown_name.clone(),
        role: claims.role.clone(),
        current_voice_channel: None,
        muted: false,
        deafened: false,
        sharing_screen: false,
        server_muted: false,
        supports_voice_extensions,
        client_level,
        activity: None,
        last_activity_update: None,
        connection: conn.clone(),
        control_tx: control_tx.clone(),
        media: sessions.media_budget(user_id),
        wrong_channel_warn: Default::default(),
    };
    sessions.register_session(session);
    initial_state.activities = sessions.activities();
    let auth_ack = ServerMessage::Authenticated {
        user_id, session_peer_id: peer_id, channels: channel_mappings, initial_state,
    };
    let encoded = match encode_message(&auth_ack) {
        Ok(encoded) => encoded,
        Err(error) => {
            sessions.unregister_session(peer_id);
            return Err(error.into());
        }
    };
    if let Err(error) = send_stream.write_all(&encoded).await {
        sessions.unregister_session(peer_id);
        return Err(error.into());
    }

    let (pref, pref_text): (String, Option<String>) = sqlx::query_as("SELECT status_pref, status_text FROM users WHERE id = ?")
        .bind(user_id.to_string())
        .fetch_optional(&pool)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| ("online".to_string(), None));
    sessions
        .broadcast_all(ServerMessage::PresenceUpdate {
            user_id,
            status: crate::api::state::status_from_pref(&pref),
            status_text: pref_text,
        })
        .await;

    tracing::info!("User '{}' ({user_id}) registered with session_peer_id={peer_id}", claims.username);

    // 8. Run concurrent loops for control send, control receive, datagrams, and uni-streams
    let conn_datagram = conn.clone();
    let conn_uni = conn.clone();
    let sfu_datagram = sfu.clone();
    let sfu_uni = sfu.clone();

    // Outbound control writer
    let mut writer_send_stream = send_stream;
    let control_writer_task = tokio::spawn(async move {
        while let Some(msg) = control_rx.recv().await {
            if let Ok(encoded) = encode_message(&msg)
                && writer_send_stream.write_all(&encoded).await.is_err()
            {
                break;
            }
        }
    });

    // Inbound control reader
    let pool_reader = pool.clone();
    let sessions_reader = sessions.clone();
    let username_reader = shown_name;

    let control_reader_task = tokio::spawn(async move {
        loop {
            let n = match recv_stream.read(&mut read_buf).await {
                Ok(Some(n)) => n,
                _ => break,
            };

            frame_buf.extend_from_slice(&read_buf[..n]);

            loop {
                match decode_message::<ClientMessage>(&mut frame_buf) {
                    Ok(client_msg) => {
                        handle_client_message(
                            client_msg,
                            peer_id,
                            user_id,
                            &username_reader,
                            &pool_reader,
                            &sessions_reader,
                        )
                        .await;
                    }
                    Err(finch_protocol::codec::CodecError::Incomplete { .. }) => break,
                    Err(e) => {
                        tracing::warn!("Codec error on control stream from peer {peer_id}: {e}");
                        return;
                    }
                }
            }
        }
    });

    // Datagram forwarder
    let datagram_task = tokio::spawn(async move {
        while let Ok(data) = conn_datagram.read_datagram().await {
            sfu_datagram.route_datagram(data, peer_id).await;
        }
    });

    // Uni-Stream forwarder: every key frame stream is read on its own task, so one that never
    // finishes cannot hold up the next. At most KEYFRAME_READERS are read at once per connection
    // (bounding memory to KEYFRAME_READERS x MAX_KEYFRAME_BYTES) and each gets a deadline.
    let uni_task = tokio::spawn(async move {
        let readers = Arc::new(tokio::sync::Semaphore::new(KEYFRAME_READERS));
        while let Ok(mut recv) = conn_uni.accept_uni().await {
            let sfu = sfu_uni.clone();
            let readers = readers.clone();
            tokio::spawn(async move {
                let Ok(_permit) = readers.acquire_owned().await else { return };
                // Header first: the body is only read for a sender that shares a screen somebody
                // watches. Anything else is stopped before a byte of it is buffered.
                let Ok(Some(hdr)) = tokio::time::timeout(KEYFRAME_READ_TIMEOUT, read_keyframe_header(&mut recv)).await else {
                    tracing::debug!("Peer {peer_id}: malformed key frame header");
                    return;
                };
                if !sfu.keyframe_wanted(hdr.channel_id, peer_id) {
                    TRAFFIC.datagrams_dropped.fetch_add(1, Ordering::Relaxed);
                    let _ = recv.stop(0u32.into());
                    return;
                }
                // One budget follows a body through reading, queued forwarding and Quinn's
                // retransmit buffers; no payload is read while waiting for it.
                let Ok(global) = KEYFRAME_GLOBAL_READERS.clone().acquire_owned().await else { return };
                match tokio::time::timeout(KEYFRAME_READ_TIMEOUT, read_keyframe_body(&mut recv, global)).await {
                    Ok(Some(payload)) => {
                        sfu.route_uni_keyframe(hdr.channel_id, peer_id, &hdr, payload).await;
                    }
                    Ok(None) => tracing::debug!("Peer {peer_id}: malformed or oversized key frame stream"),
                    Err(_) => {
                        tracing::warn!("Peer {peer_id}: key frame stream stalled; abandoning it");
                        let _ = recv.stop(0u32.into());
                    }
                }
            });
        }
    });

    // Wait until any task finishes (disconnection)
    tokio::select! {
        _ = control_reader_task => {},
        _ = datagram_task => {},
        _ = uni_task => {},
    }

    // Cleanup upon disconnect
    control_writer_task.abort();
    let left_voice = sessions
        .sessions
        .get(&peer_id)
        .and_then(|s| s.current_voice_channel)
        .and_then(|short_id| sessions.short_to_channel.get(&short_id).map(|c| *c));
    let was_sharing_in = sessions
        .sessions
        .get(&peer_id)
        .and_then(|s| s.sharing_screen.then_some(s.current_voice_channel).flatten());
    sessions.unregister_session(peer_id);
    if let Some(short_id) = was_sharing_in {
        sessions
            .broadcast_voice(short_id, ServerMessage::ScreenShareStopped { peer_id, reason: ShareEndReason::Disconnected }, None)
            .await;
    }
    if let Some(channel_id) = left_voice {
        sessions
            .broadcast_all(ServerMessage::UserLeftVoice {
                user_id,
                peer_id,
                channel_id,
            })
            .await;
    }
    if !sessions.user_to_peer.contains_key(&user_id) {
        let _ = sqlx::query("UPDATE users SET last_seen = ? WHERE id = ?")
            .bind(crate::api::invites::now_secs())
            .bind(user_id.to_string())
            .execute(&pool)
            .await;
        sessions
            .broadcast_all(ServerMessage::PresenceUpdate {
                user_id,
                status: UserStatus::Offline,
                status_text: None,
            })
            .await;
    }

    tracing::info!("User '{}' ({user_id}) session {peer_id} disconnected", claims.username);

    Ok(())
}

/// Attachments linked to a message, in the shape clients receive them.
async fn linked_attachments(pool: &SqlitePool, message_id: Uuid) -> Vec<AttachmentInfo> {
    crate::chat::attachments_for(pool, &[message_id.to_string()])
        .await
        .unwrap_or_default()
        .remove(&message_id.to_string())
        .unwrap_or_default()
}

/// If `peer_id` is sharing its screen, clear that and tell the voice room `short_id`.
async fn stop_share_if_active(sessions: &SessionManager, peer_id: u32, short_id: u32, reason: ShareEndReason) {
    if sessions.set_sharing(peer_id, false) {
        sessions
            .broadcast_voice(short_id, ServerMessage::ScreenShareStopped { peer_id, reason }, Some(peer_id))
            .await;
    }
}

/// Key frame streams read concurrently per connection.
const KEYFRAME_READERS: usize = 4;

/// A key frame stream must complete within this time.
const KEYFRAME_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Distinct key frame bodies retained across reading and all recipients' sends. Four maximum
/// frames use 40 MiB, leaving room for thumbnail decode, sign-in hashing and read assembly.
const KEYFRAME_GLOBAL_LIMIT: usize = 4;
static KEYFRAME_GLOBAL_READERS: LazyLock<Arc<tokio::sync::Semaphore>> =
    LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(KEYFRAME_GLOBAL_LIMIT)));

/// Read the media header that starts a key frame stream.
async fn read_keyframe_header(recv: &mut quinn::RecvStream) -> Option<MediaHeader> {
    let mut hdr_bytes = [0u8; MEDIA_HEADER_SIZE];
    recv.read_exact(&mut hdr_bytes).await.ok()?;
    MediaHeader::from_slice(&hdr_bytes).ok()
}

/// The permit belongs to the allocation, including every forwarded or retransmitted Bytes slice.
struct KeyframeBody {
    bytes: Vec<u8>,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

impl AsRef<[u8]> for KeyframeBody {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

/// Read at most `MAX_KEYFRAME_BYTES`; release the budget only after the last body reference drops.
async fn read_keyframe_body(recv: &mut quinn::RecvStream, permit: tokio::sync::OwnedSemaphorePermit) -> Option<Bytes> {
    let bytes = recv.read_to_end(MAX_KEYFRAME_BYTES).await.ok()?;
    Some(Bytes::from_owner(KeyframeBody { bytes, _permit: permit }))
}

/// Maximum length of a chat message in characters.
pub(crate) const MAX_MESSAGE_CHARS: usize = 4000;

/// Send a message to one client without holding any session guard across the `.await`.
async fn send_to(sessions: &SessionManager, peer_id: u32, message: ServerMessage) {
    let tx = sessions.sessions.get(&peer_id).map(|s| s.control_tx.clone());
    if let Some(tx) = tx {
        let _ = tx.send(message).await;
    }
}

/// Tell the sender its message was refused: by id when it supplied one, so the client can roll
/// back exactly that message, otherwise with a plain error.
async fn reject_message(
    sessions: &SessionManager,
    peer_id: u32,
    client_msg_id: Option<Uuid>,
    code: u16,
    message: String,
) {
    let reply = match client_msg_id {
        Some(client_msg_id) => ServerMessage::MessageRejected { client_msg_id, code, message },
        None => ServerMessage::Error { code, message },
    };
    send_to(sessions, peer_id, reply).await;
}

/// Both kinds of flock call share one budget: one call per person per 10 seconds.
const FLOCK_CALL_WINDOW: std::time::Duration = std::time::Duration::from_secs(10);

/// Tell the sender why a command was refused.
fn report(sessions: &SessionManager, peer_id: u32, result: std::result::Result<(), ServerError>) {
    if let Err(error) = result {
        let code = match error {
            ServerError::Forbidden => 403,
            ServerError::Unauthorized => 401,
            ServerError::NotFound(_) => 404,
            ServerError::TooManyRequests(_) => 429,
            _ => 400,
        };
        refuse_call(sessions, peer_id, code, error.to_string());
    }
}

fn refuse_call(sessions: &SessionManager, peer_id: u32, code: u16, message: impl Into<String>) {
    sessions.send_control_to_peer(peer_id, &ServerMessage::Error { code, message: message.into() });
}

/// Joining and starting a screen share make the whole room react: at most this many per person per window.
const VOICE_CHANGE_WINDOW: std::time::Duration = std::time::Duration::from_secs(10);
const VOICE_CHANGE_MAX: usize = 20;

/// Count one voice change of `kind`; replies with an error and returns `true` when it is over the limit.
/// `what` names the refused action in the message ("room joins", "screen shares"), so the client can tell them apart.
fn refuse_voice_change(sessions: &SessionManager, peer_id: u32, user_id: Uuid, kind: &str, what: &str) -> bool {
    match sessions.allow_action(user_id, kind, VOICE_CHANGE_MAX, VOICE_CHANGE_WINDOW) {
        Ok(()) => false,
        Err(seconds) => {
            refuse_call(sessions, peer_id, 429, format!("Wait {seconds} s; too many {what}"));
            true
        }
    }
}

/// Mute and deafen changes are always stored. Only their broadcast is limited: when the window is
/// full, one trailing broadcast of the state as it is then is scheduled, so the room ends up with
/// the final state and the sender is never refused.
async fn broadcast_voice_state(sessions: &SessionManager, peer_id: u32, user_id: Uuid, muted: bool, deafened: bool) {
    const VOICE_STATE_BROADCASTS: usize = 10;
    match sessions.allow_action(user_id, "voice_state", VOICE_STATE_BROADCASTS, VOICE_CHANGE_WINDOW) {
        // Sent inline, not in a task: two quick toggles must reach the room in the order they were sent.
        Ok(()) => {
            sessions.broadcast_all(ServerMessage::UserVoiceStateChanged { peer_id, muted, deafened }).await;
        }
        Err(wait_secs) => {
            // Keyed by peer, not user: a new session of the same person must not inherit an old one's flag.
            if !sessions.mark_voice_broadcast_pending(peer_id) {
                return;
            }
            let sessions = sessions.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(wait_secs)).await;
                sessions.clear_voice_broadcast_pending(peer_id);
                let current = sessions
                    .sessions
                    .get(&peer_id)
                    .filter(|session| session.current_voice_channel.is_some())
                    .map(|session| (session.muted, session.deafened));
                if let Some((muted, deafened)) = current {
                    sessions.broadcast_all(ServerMessage::UserVoiceStateChanged { peer_id, muted, deafened }).await;
                }
            });
        }
    }
}

async fn is_voice_channel(pool: &SqlitePool, channel_id: Uuid) -> bool {
    sqlx::query_scalar::<_, String>("SELECT channel_type FROM channels WHERE id = ?")
        .bind(channel_id.to_string())
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .is_some_and(|kind| kind == "voice")
}

/// "Позвать за собой": everybody in my room (except me) gets a call to `target`. I fly there myself.
async fn call_flock(sessions: &SessionManager, pool: &SqlitePool, peer_id: u32, user_id: Uuid, username: &str, target: Uuid) {
    let room = sessions.sessions.get(&peer_id).and_then(|s| s.current_voice_channel);
    let Some(room) = room else {
        return refuse_call(sessions, peer_id, 400, "Join a voice room first");
    };
    if !is_voice_channel(pool, target).await {
        return refuse_call(sessions, peer_id, 400, "Unknown voice room");
    }
    if let Err(seconds) = sessions.allow_action(user_id, "flock", 1, FLOCK_CALL_WINDOW) {
        return refuse_call(sessions, peer_id, 429, format!("Wait {seconds} s before calling again"));
    }
    let call = ServerMessage::FlockCall { from_user_id: user_id, from_name: username.to_string(), channel_id: target };
    sessions.broadcast_voice(room, call, Some(peer_id)).await;
}

/// "Позвать сюда": one online person who is not in my room gets a call to my room.
async fn call_user(sessions: &SessionManager, peer_id: u32, user_id: Uuid, username: &str, callee: Uuid) {
    let room = sessions.sessions.get(&peer_id).and_then(|s| s.current_voice_channel);
    let Some(room) = room else {
        return refuse_call(sessions, peer_id, 400, "Join a voice room first");
    };
    let Some(channel_id) = sessions.short_to_channel.get(&room).map(|id| *id) else {
        return refuse_call(sessions, peer_id, 400, "Unknown voice room");
    };
    if callee == user_id {
        return refuse_call(sessions, peer_id, 400, "You cannot call yourself");
    }
    let Some(callee_peer) = sessions.user_to_peer.get(&callee).map(|peer| *peer) else {
        return refuse_call(sessions, peer_id, 404, "That person is offline");
    };
    let callee_room = sessions.sessions.get(&callee_peer).and_then(|s| s.current_voice_channel);
    if callee_room == Some(room) {
        return refuse_call(sessions, peer_id, 400, "They are already in this room");
    }
    if let Err(seconds) = sessions.allow_action(user_id, "flock", 1, FLOCK_CALL_WINDOW) {
        return refuse_call(sessions, peer_id, 429, format!("Wait {seconds} s before calling again"));
    }
    let call = ServerMessage::FlockCall { from_user_id: user_id, from_name: username.to_string(), channel_id };
    sessions.send_control_to_peer(callee_peer, &call);
}

/// One soundboard sound per person every 3 seconds.
const SOUND_WINDOW: std::time::Duration = std::time::Duration::from_secs(3);

/// Soundboard: the sound goes to everybody in my voice room, me included. Nothing is mixed into voice.
async fn play_sound(sessions: &SessionManager, pool: &SqlitePool, peer_id: u32, user_id: Uuid, sound_id: Uuid) {
    if !crate::api::soundboard::is_enabled(sessions) {
        return refuse_call(sessions, peer_id, 404, "Soundboard is unavailable");
    }
    let room = sessions.sessions.get(&peer_id).and_then(|s| s.current_voice_channel);
    let Some(room) = room else {
        return refuse_call(sessions, peer_id, 400, "Join a voice room first");
    };
    if sessions.sessions.get(&peer_id).is_some_and(|s| s.server_muted) {
        return refuse_call(sessions, peer_id, 403, "A moderator has muted you");
    }
    let exists = sqlx::query_scalar::<_, i64>("SELECT 1 FROM soundboard_sounds WHERE id = ?")
        .bind(sound_id.to_string())
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
    if exists.is_none() {
        return refuse_call(sessions, peer_id, 404, "Unknown sound");
    }
    if let Err(seconds) = sessions.allow_action(user_id, "sound", 1, SOUND_WINDOW) {
        return refuse_call(sessions, peer_id, 429, format!("Wait {seconds} s before the next sound"));
    }
    sessions.broadcast_voice(room, ServerMessage::SoundPlayed { sound_id, user_id }, None).await;
}

/// Handle a single incoming ClientMessage on the Control Stream.
async fn handle_client_message(
    msg: ClientMessage,
    peer_id: u32,
    user_id: Uuid,
    username: &str,
    pool: &SqlitePool,
    sessions: &SessionManager,
) {
    // The name may have been changed since the session started.
    let current_name = sessions.sessions.get(&peer_id).map(|s| s.username.clone());
    let username = current_name.as_deref().unwrap_or(username);
    match msg {
        ClientMessage::MusicCommand { command } => {
            let result = match sessions.music.get() {
                Some(music) => music.command(sessions, peer_id, command).await,
                None => Err(ServerError::NotFound("Music is unavailable".into())),
            };
            report(sessions, peer_id, result);
        }
        ClientMessage::Ping { timestamp } => {
            // Clone the sender so no DashMap guard is held across the `.await`.
            let tx = sessions.sessions.get(&peer_id).map(|s| s.control_tx.clone());
            if let Some(tx) = tx {
                let _ = tx.send(ServerMessage::Pong { timestamp }).await;
            }
        }

        ClientMessage::SendMessage {
            channel_id,
            content,
            attachments,
            client_msg_id,
            reply_to,
        } => {
            if let Err(wait) = sessions.allow_message(user_id) {
                reject_message(sessions, peer_id, client_msg_id, 429, format!("You are sending messages too fast. Wait {wait} s")).await;
                return;
            }
            let content = content.trim().to_string();
            if (content.is_empty() && attachments.is_empty()) || content.chars().count() > MAX_MESSAGE_CHARS {
                reject_message(
                    sessions,
                    peer_id,
                    client_msg_id,
                    400,
                    format!("Message must be 1..={MAX_MESSAGE_CHARS} characters"),
                )
                .await;
                return;
            }
            let channel_type: Option<String> =
                sqlx::query_scalar("SELECT channel_type FROM channels WHERE id = ?")
                    .bind(channel_id.to_string())
                    .fetch_optional(pool)
                    .await
                    .unwrap_or(None);
            if channel_type.as_deref() != Some("text") {
                reject_message(sessions, peer_id, client_msg_id, 400, "Unknown text channel".to_string()).await;
                return;
            }

            // A reply must answer a message of the same channel.
            if let Some(original) = reply_to {
                let same_channel: Option<i64> = sqlx::query_scalar("SELECT 1 FROM messages WHERE id = ? AND channel_id = ?")
                    .bind(original.to_string())
                    .bind(channel_id.to_string())
                    .fetch_optional(pool)
                    .await
                    .unwrap_or(None);
                if same_channel.is_none() {
                    reject_message(sessions, peer_id, client_msg_id, 400, "The message you reply to no longer exists".to_string()).await;
                    return;
                }
            }

            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64;

            // Generate UUID v7 for time-sorted message ID
            let message_id = Uuid::now_v7();

            let res = sqlx::query(
                "INSERT INTO messages (id, channel_id, author_id, content, created_at, client_msg_id, reply_ref) VALUES (?, ?, ?, ?, ?, ?, ?)"
            )
            .bind(message_id.to_string())
            .bind(channel_id.to_string())
            .bind(user_id.to_string())
            .bind(&content)
            .bind(now)
            .bind(client_msg_id.map(|id| id.to_string()))
            .bind(reply_to.map(|id| id.to_string()))
            .execute(pool)
            .await;

            match &res {
                // A retry with an id this author already used: already stored and broadcast.
                Err(sqlx::Error::Database(e)) if e.is_unique_violation() => return,
                Err(e) => {
                    tracing::error!("Failed to store message from peer {peer_id}: {e}");
                    reject_message(sessions, peer_id, client_msg_id, 500, "Message could not be saved".to_string())
                        .await;
                }
                Ok(_) => {}
            }

            if res.is_ok() {
                // Link attachments to this message: only the uploader's own, not yet used files.
                for att_id in &attachments {
                    let _ = sqlx::query(
                        "UPDATE attachments SET message_id = ? WHERE id = ? AND uploader_id = ? AND message_id IS NULL",
                    )
                    .bind(message_id.to_string())
                    .bind(att_id.to_string())
                    .bind(user_id.to_string())
                    .execute(pool)
                    .await;
                }
                let linked = linked_attachments(pool, message_id).await;
                let mentions = crate::chat::resolve_mentions(pool, &content).await;
                for mentioned in &mentions {
                    let _ = sqlx::query("INSERT OR IGNORE INTO message_mentions (message_id, user_id) VALUES (?, ?)")
                        .bind(message_id.to_string())
                        .bind(mentioned.to_string())
                        .execute(pool)
                        .await;
                }
                let quote = match reply_to {
                    Some(original) => Some(crate::chat::reply_ref(pool, original).await),
                    None => None,
                };

                // Broadcast NewMessage to all connected users
                let new_msg = ServerMessage::NewMessage {
                    message_id,
                    channel_id,
                    author_id: user_id,
                    author_name: username.to_string(),
                    content,
                    attachments: linked,
                    timestamp: now,
                    client_msg_id,
                    reply_to: quote,
                    mentions,
                };
                sessions.broadcast_all(new_msg).await;
            }
        }

        ClientMessage::JoinVoice { channel_id } => {
            // Re-joining the room the session is already in changes nothing, so it is not counted.
            let already_in_room = sessions.channel_to_short.get(&channel_id).map(|s| *s).is_some_and(|short| {
                sessions.sessions.get(&peer_id).and_then(|s| s.current_voice_channel) == Some(short)
            });
            if !already_in_room && refuse_voice_change(sessions, peer_id, user_id, "join_voice", "room joins") {
                return;
            }
            if let Some(short_id) = sessions.channel_to_short.get(&channel_id).map(|s| *s) {
                let old_room = sessions.sessions.get(&peer_id).and_then(|s| s.current_voice_channel);
                if let Some(old_room) = old_room.filter(|old| *old != short_id) {
                    stop_share_if_active(sessions, peer_id, old_room, ShareEndReason::Left).await;
                }
                sessions.join_voice(peer_id, short_id);

                let event = ServerMessage::UserJoinedVoice {
                    user_id,
                    peer_id,
                    username: username.to_string(),
                    channel_id,
                };
                sessions.broadcast_all(event).await;
                if let Some(music) = sessions.music.get() { music.send_state(sessions, peer_id); }
                crate::activities::send_state(sessions, peer_id).await;
            }
        }

        ClientMessage::LeaveVoice => {
            let voice_info = if let Some(session) = sessions.sessions.get(&peer_id) {
                session.current_voice_channel.and_then(|short_id| {
                    sessions.short_to_channel.get(&short_id).map(|c_uuid| (short_id, *c_uuid))
                })
            } else {
                None
            };

            if let Some((short_id, c_id)) = voice_info {
                sessions.leave_voice(peer_id, short_id);
                stop_share_if_active(sessions, peer_id, short_id, ShareEndReason::Left).await;

                let event = ServerMessage::UserLeftVoice {
                    user_id,
                    peer_id,
                    channel_id: c_id,
                };
                sessions.broadcast_all(event).await;
            }
        }

        ClientMessage::UpdateVoiceState { muted, deafened } => {
            let updated = if let Some(mut session) = sessions.sessions.get_mut(&peer_id) {
                session.muted = muted;
                session.deafened = deafened;
                true
            } else {
                false
            };

            if updated {
                broadcast_voice_state(sessions, peer_id, user_id, muted, deafened).await;
            }
        }

        ClientMessage::StartScreenShare {
            codec,
            width,
            height,
            fps,
        } => {
            if refuse_voice_change(sessions, peer_id, user_id, "screen_start", "screen shares") {
                return;
            }
            let short_id = sessions.sessions.get(&peer_id).and_then(|s| s.current_voice_channel);
            if let Some(short_id) = short_id {
                sessions.set_sharing(peer_id, true);
                let event = ServerMessage::ScreenShareStarted {
                    user_id,
                    peer_id,
                    codec,
                    width,
                    height,
                    fps,
                };
                sessions.broadcast_voice(short_id, event, Some(peer_id)).await;
            }
        }

        ClientMessage::StopScreenShare => {
            let short_id = sessions.sessions.get(&peer_id).and_then(|s| s.current_voice_channel);
            if let Some(short_id) = short_id {
                sessions.set_sharing(peer_id, false);
                let event = ServerMessage::ScreenShareStopped { peer_id, reason: ShareEndReason::Stopped };
                sessions.broadcast_voice(short_id, event, Some(peer_id)).await;
            }
        }

        ClientMessage::SubscribeScreenShare { target_user_id } => {
            let target_peer = sessions.user_to_peer.get(&target_user_id).map(|p| *p);
            if let Some(target_peer) = target_peer {
                sessions.subscribe_screen(peer_id, target_peer);
            }
        }

        ClientMessage::UnsubscribeScreenShare { target_user_id } => {
            if let Some(target_peer) = sessions.user_to_peer.get(&target_user_id) {
                sessions.unsubscribe_screen(peer_id, *target_peer);
            }
        }

        ClientMessage::SetStatus { status, text } => {
            if status == UserStatus::Offline || sessions.allow_action(user_id, "status", 10, std::time::Duration::from_secs(10)).is_err() {
                return;
            }
            let text = crate::api::state::clean_status_text(text.as_deref());
            let saved = sqlx::query("UPDATE users SET status_pref = ?, status_text = ? WHERE id = ?")
                .bind(crate::api::state::pref_of_status(status))
                .bind(&text)
                .bind(user_id.to_string())
                .execute(pool)
                .await;
            if saved.is_ok() {
                sessions.broadcast_all(ServerMessage::PresenceUpdate { user_id, status, status_text: text }).await;
            }
        }

        ClientMessage::SetActivity { game } => {
            let dnd = if game.is_some() {
                sqlx::query_scalar::<_, String>("SELECT status_pref FROM users WHERE id = ?")
                    .bind(user_id.to_string()).fetch_optional(pool).await.ok().flatten()
                    .is_none_or(|status| status == "dnd")
            } else { false };
            sessions.set_activity(peer_id, if dnd { None } else { game.as_deref() }, std::time::Instant::now());
        }

        ClientMessage::CallFlock { target_channel } => {
            call_flock(sessions, pool, peer_id, user_id, username, target_channel).await;
        }

        ClientMessage::CallUser { user_id: callee } => {
            call_user(sessions, peer_id, user_id, username, callee).await;
        }

        ClientMessage::RingUser { user_id: callee, ringtone } => {
            let do_not_disturb = sqlx::query_scalar::<_, String>("SELECT status_pref FROM users WHERE id = ?")
                .bind(callee.to_string())
                .fetch_optional(pool)
                .await
                .ok()
                .flatten()
                .is_some_and(|status| status == "dnd");
            report(sessions, peer_id, sessions.ring_user(peer_id, user_id, username, callee, &ringtone, do_not_disturb));
        }

        ClientMessage::CancelRing { ring_id } => {
            sessions.finish_rings(RingStatus::Cancelled, |ring| ring.id == ring_id && ring.caller == user_id);
        }

        ClientMessage::AnswerRing { ring_id, accept } => {
            let status = if accept { RingStatus::Accepted } else { RingStatus::Declined };
            sessions.finish_rings(status, |ring| ring.id == ring_id && ring.callee == user_id);
        }

        ClientMessage::RoomActivityCommand { command } => {
            report(sessions, peer_id, crate::activities::command(sessions, peer_id, command).await);
        }

        ClientMessage::PlaySound { sound_id } => {
            play_sound(sessions, pool, peer_id, user_id, sound_id).await;
        }

        ClientMessage::Typing { channel_id } => {
            const TYPING_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);
            if !sessions.channel_to_short.contains_key(&channel_id) {
                return;
            }
            let now = std::time::Instant::now();
            let recent = sessions
                .last_typing
                .get(&user_id)
                .is_some_and(|last| now.duration_since(*last) < TYPING_INTERVAL);
            if recent {
                return;
            }
            sessions.last_typing.insert(user_id, now);
            sessions
                .broadcast_except_user(
                    ServerMessage::UserTyping { channel_id, user_id, username: username.to_string() },
                    user_id,
                )
                .await;
        }

        ClientMessage::RequestKeyframe { target_peer_id } => {
            // Only a viewer of that share may ask its streamer for a keyframe, and not more than twice a second.
            if !sessions.is_screen_viewer(peer_id, target_peer_id) || !sessions.allow_keyframe_request(peer_id, target_peer_id) {
                return;
            }
            let tx = sessions.sessions.get(&target_peer_id).map(|s| s.control_tx.clone());
            if let Some(tx) = tx {
                let _ = tx.send(ServerMessage::KeyframeRequested).await;
            }
        }

        _ => {}
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) async fn keyframe_connection_pair(stream_window: u32) -> Result<(quinn::Endpoint, quinn::Endpoint, quinn::Connection, quinn::Connection)> {
        let (cert, key) = generate_self_signed_cert()?;
        let server = quinn::Endpoint::server(make_server_config_with(cert.clone(), key)?, "127.0.0.1:0".parse()?)?;
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert)?;
        let mut tls = rustls::ClientConfig::builder().with_root_certificates(roots).with_no_client_auth();
        tls.alpn_protocols = vec![b"finchspeak/0.1".to_vec()];
        let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)?;
        let mut config = quinn::ClientConfig::new(Arc::new(crypto));
        let mut transport = quinn::TransportConfig::default();
        transport.stream_receive_window(stream_window.into());
        config.transport_config(Arc::new(transport));
        let mut client = quinn::Endpoint::client("127.0.0.1:0".parse()?)?;
        client.set_default_client_config(config);
        let connecting = client.connect(server.local_addr()?, "localhost")?;
        let incoming = async { server.accept().await.context("test endpoint closed")?.await.context("test handshake failed") };
        let (remote, local) = tokio::time::timeout(std::time::Duration::from_secs(3), async { tokio::join!(connecting, incoming) }).await?;
        Ok((server, client, local?, remote?))
    }

    /// Exercise the production reader so forwarding tests inherit exactly its payload ownership.
    pub(crate) async fn test_keyframe_body(gate: Arc<tokio::sync::Semaphore>, data: Vec<u8>) -> Result<Bytes> {
        let (_server, _client, receiver, sender) = keyframe_connection_pair(8192).await?;
        let mut stream = sender.open_uni().await?;
        stream.write_all(&data).await?;
        stream.finish()?;
        let mut receive = receiver.accept_uni().await?;
        read_keyframe_body(&mut receive, gate.acquire_owned().await?).await.context("test body was refused")
    }

    #[tokio::test]
    async fn a_keyframe_read_permit_follows_every_body_clone() -> Result<()> {
        let gate = Arc::new(tokio::sync::Semaphore::new(1));
        let body = test_keyframe_body(gate.clone(), vec![7; 128]).await?;
        assert!(gate.clone().try_acquire_owned().is_err(), "a buffered body must keep its read permit");
        let viewer_one = body.clone();
        let viewer_two = body.slice(64..);
        drop(body);
        drop(viewer_one);
        assert!(gate.clone().try_acquire_owned().is_err(), "the last viewer's slice must retain the whole body budget");
        drop(viewer_two);
        assert_eq!(gate.available_permits(), 1);
        Ok(())
    }

    /// The certificate must survive restarts, otherwise every client's pinned
    /// fingerprint breaks on each server start (AUD-005).
    #[test]
    fn certificate_is_persisted_across_restarts() {
        let dir = std::env::temp_dir().join(format!("finch-tls-{}", Uuid::new_v4()));
        let (cert_first, _) = load_or_create_cert(&dir).unwrap();
        let (cert_second, _) = load_or_create_cert(&dir).unwrap();
        assert_eq!(cert_first.as_ref(), cert_second.as_ref());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The private key is owner-only when created, and a key left world-readable by an
    /// older version is restricted at the next start. Unix only: Windows has no mode bits.
    #[cfg(unix)]
    #[test]
    fn private_key_is_owner_only_and_tightened_on_start() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("key.der");
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;

        load_or_create_cert(dir.path()).unwrap();
        assert_eq!(mode(&key_path), 0o600, "new key must be owner-only");

        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        load_or_create_cert(dir.path()).unwrap();
        assert_eq!(mode(&key_path), 0o600, "existing key must be tightened at startup");
    }
}
