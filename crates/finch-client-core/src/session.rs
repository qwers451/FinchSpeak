//! QUIC session: authentication on the control stream and background I/O tasks.
//!
//! Everything received from the server is delivered as [`SessionEvent`]s on a
//! bounded channel. Media datagrams are dropped when the channel is full;
//! control messages, keyframe streams and disconnects are never dropped.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::{Bytes, BytesMut};
use dashmap::DashMap;
use finch_protocol::codec::{decode_message, encode_message, CodecError};
use finch_protocol::media::{MediaHeader, MAX_KEYFRAME_BYTES, MEDIA_HEADER_SIZE};
use finch_protocol::messages::{ClientMessage, ServerMessage};
use finch_protocol::models::{ChannelMapping, ServerState};
use quinn::{Connection, Endpoint};
use tokio::sync::mpsc;
use tracing::{debug, error, info};
use uuid::Uuid;

use crate::error::ClientError;
use crate::tofu::{create_client_config_with, TofuIssue, TofuIssueSlot};

/// Capacity of the session event queue.
pub const EVENT_QUEUE_CAPACITY: usize = 1024;


/// Interval between keep-alive pings on the control stream.
const PING_INTERVAL: Duration = Duration::from_secs(4);

/// Where and how to connect.
#[derive(Debug, Clone)]
pub struct ConnectParams {
    pub quic_addr: SocketAddr,
    pub hostname: String,
    pub token: String,
    /// Reject servers whose fingerprint is not pinned yet (the UI asks the user) instead of
    /// pinning the first fingerprint seen.
    pub require_known_fingerprint: bool,
}

/// An authenticated QUIC session.
#[derive(Debug, Clone)]
pub struct Session {
    pub connection: Connection,
    pub control_tx: mpsc::Sender<ClientMessage>,
    pub voice_ack: VoiceAck,
    pub user_id: Uuid,
    pub session_peer_id: u32,
    pub channels: Vec<ChannelMapping>,
    pub initial_state: ServerState,
}

/// Something received from the server.
#[derive(Debug, Clone)]
// Control messages are the common case and are moved, not copied; boxing them would only add an
// allocation per message to keep the rarer datagram variant small.
#[allow(clippy::large_enum_variant)]
pub enum SessionEvent {
    /// Control stream message (including `Pong`).
    Control(ServerMessage),
    /// Raw media datagram (20-byte header + payload).
    Datagram(Bytes),
    /// A uni-directional stream (video key frame) was opened; its body is still being read.
    /// Delta frames received from now on may depend on it.
    UniStreamStarted { header: MediaHeader },
    /// Media received on a uni-directional stream (video keyframes).
    UniStream { header: MediaHeader, payload: Bytes },
    /// The control stream ended; the session is unusable.
    ConnectionLost(String),
}

/// Received independently of the UI event pump (which may be waiting on the room lock).
#[derive(Clone, Debug)]
pub struct VoiceAck(tokio::sync::broadcast::Sender<Option<Uuid>>);

impl VoiceAck {
    /// Callers serialize transitions. On ambiguity reconnect instead of consuming a late reply.
    pub async fn join(&self, tx: &mpsc::Sender<ClientMessage>, connection: &Connection, channel_id: Uuid) -> Result<(), String> {
        let mut rx = self.0.subscribe();
        let reply = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tx.send(ClientMessage::JoinVoice { channel_id }).await.ok()?;
            loop {
                match rx.recv().await.ok()? {
                    Some(id) if id != channel_id => continue,
                    result => return Some(result.is_some()),
                }
            }
        }).await;
        match reply {
            Ok(Some(true)) => Ok(()),
            Ok(Some(false)) => Err("room refused".into()),
            _ => {
                connection.close(0u32.into(), b"room acknowledgement lost");
                Err("Voice join not acknowledged".into())
            }
        }
    }
}

impl Session {
    /// Send a raw media datagram.
    pub fn send_datagram(&self, packet: Bytes) -> Result<(), ClientError> {
        self.connection
            .send_datagram(packet)
            .map_err(|e| ClientError::Quic(e.to_string()))
    }

    /// Largest datagram the connection currently accepts (None if datagrams are unsupported).
    pub fn max_datagram_size(&self) -> Option<usize> {
        self.connection.max_datagram_size()
    }

    /// Send a video key frame (header + body) on its own uni-directional stream.
    pub async fn send_keyframe(&self, header: &MediaHeader, data: &[u8]) -> Result<(), ClientError> {
        send_keyframe_on(&self.connection, header, data).await
    }
}

/// Send a video key frame (header + body) on its own uni-directional stream of `connection`.
pub async fn send_keyframe_on(connection: &Connection, header: &MediaHeader, data: &[u8]) -> Result<(), ClientError> {
    let quic = |e: &dyn std::fmt::Display| ClientError::Quic(e.to_string());
    let mut stream = connection.open_uni().await.map_err(|e| quic(&e))?;
    stream.write_all(&header.to_bytes()).await.map_err(|e| quic(&e))?;
    stream.write_all(data).await.map_err(|e| quic(&e))?;
    stream.finish().map_err(|e| quic(&e))?;
    Ok(())
}

/// How long a live key frame may take to be acknowledged before a newer one is worth more.
const LIVE_KEYFRAME_DEADLINE: Duration = Duration::from_millis(950);

/// What became of a key frame sent with [`send_live_keyframe`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveKeyframe {
    /// The server has it.
    Done,
    /// The server answered that nobody watches this share.
    Refused,
    /// Withdrawn because `obsolete` changed.
    Superseded,
    /// Not delivered in time, or the connection failed.
    Lost,
}

/// Ask the server whether anybody watches our share: it refuses a key frame of an unwatched one as
/// soon as it has the header. Only the header is sent and then withdrawn, so viewers never see it.
/// `None` when the connection could not tell.
pub async fn probe_audience(connection: &Connection, header: &MediaHeader) -> Option<bool> {
    let wait = connection.rtt() * 2 + Duration::from_millis(100);
    let mut stream = tokio::time::timeout(wait, connection.open_uni()).await.ok()?.ok()?;
    let _ = stream.set_priority(1);
    let answer = match stream.write_all(&header.to_bytes()).await {
        Ok(()) => tokio::time::timeout(wait, stream.stopped()).await,
        Err(quinn::WriteError::Stopped(_)) => return Some(false),
        Err(_) => return None,
    };
    match answer {
        Ok(Ok(Some(_))) => Some(false),
        Ok(_) => None,
        Err(_) => {
            let _ = stream.reset(0u32.into());
            Some(true)
        }
    }
}

/// [`send_keyframe_on`] for a running share. Quinn accepts a whole key frame into its buffers at
/// once and would retransmit it for as long as it takes, so on a slow uplink expired key frames
/// starve the ones that replace them. An undelivered one is reset after a deadline, or as soon as
/// `obsolete` changes.
pub async fn send_live_keyframe(
    connection: &Connection,
    header: &MediaHeader,
    data: bytes::Bytes,
    mut obsolete: tokio::sync::watch::Receiver<u32>,
) -> LiveKeyframe {
    let deadline = tokio::time::Instant::now() + LIVE_KEYFRAME_DEADLINE;
    let Ok(Ok(mut stream)) = tokio::time::timeout_at(deadline, connection.open_uni()).await else {
        return LiveKeyframe::Lost;
    };
    let delivery = async {
        let stopped = |e: &quinn::WriteError| matches!(e, quinn::WriteError::Stopped(_));
        for part in [bytes::Bytes::copy_from_slice(&header.to_bytes()), data] {
            if let Err(e) = stream.write_chunk(part).await {
                return if stopped(&e) { LiveKeyframe::Refused } else { LiveKeyframe::Lost };
            }
        }
        let _ = stream.finish();
        // Resolves once everything is acknowledged, or the server stops the stream.
        match stream.stopped().await {
            Ok(None) => LiveKeyframe::Done,
            Ok(Some(_)) => LiveKeyframe::Refused,
            Err(_) => LiveKeyframe::Lost,
        }
    };
    let outcome = tokio::select! {
        result = tokio::time::timeout_at(deadline, delivery) => result.unwrap_or(LiveKeyframe::Lost),
        Ok(()) = obsolete.changed() => LiveKeyframe::Superseded,
    };
    if !matches!(outcome, LiveKeyframe::Done | LiveKeyframe::Refused) {
        // Dropping the stream would finish it and keep retransmitting.
        let _ = stream.reset(0u32.into());
    }
    outcome
}

/// Connect, authenticate with `params.token`, and start the session I/O tasks.
pub async fn connect(
    params: ConnectParams,
    fingerprints: Arc<DashMap<String, String>>,
) -> Result<(Session, mpsc::Receiver<SessionEvent>), ClientError> {
    let issue: TofuIssueSlot = Arc::new(Mutex::new(None));
    let client_config = create_client_config_with(
        &params.hostname,
        fingerprints,
        params.require_known_fingerprint,
        issue.clone(),
    )?;

    let socket = finch_protocol::transport::bind_media(SocketAddr::from(([0, 0, 0, 0], 0)))
        .map_err(|e| ClientError::Quic(e.to_string()))?;
    let mut endpoint = Endpoint::new(Default::default(), None, socket, Arc::new(quinn::TokioRuntime))
        .map_err(|e| ClientError::Quic(e.to_string()))?;
    endpoint.set_default_client_config(client_config);

    info!("Connecting via QUIC to {} ({})", params.quic_addr, params.hostname);
    let connection = match endpoint
        .connect(params.quic_addr, &params.hostname)
        .map_err(|e| ClientError::Quic(e.to_string()))?
        .await
    {
        Ok(c) => c,
        Err(e) => {
            let reported = issue.lock().ok().and_then(|mut slot| slot.take());
            return Err(match reported {
                Some(TofuIssue::Unknown { fingerprint }) => ClientError::UntrustedServer {
                    hostname: params.hostname,
                    fingerprint,
                },
                Some(TofuIssue::Mismatch { expected, actual }) => ClientError::FingerprintMismatch {
                    hostname: params.hostname,
                    expected,
                    actual,
                },
                None => ClientError::Quic(e.to_string()),
            });
        }
    };
    info!("QUIC TLS handshake completed successfully");

    // Open bi-stream for Control Stream
    let (mut send_stream, mut recv_stream) = connection
        .open_bi()
        .await
        .map_err(|e| ClientError::Quic(e.to_string()))?;

    // Step 1: Send Authenticate message
    let encoded = encode_message(&ClientMessage::Authenticate {
        token: params.token,
        supports_voice_extensions: true,
        client_level: finch_protocol::CLIENT_LEVEL_1_10,
    })?;
    send_stream
        .write_all(&encoded)
        .await
        .map_err(|e| ClientError::Quic(e.to_string()))?;

    // Step 2: Receive Authenticated response
    let mut frame_buf = BytesMut::new();
    let mut read_buf = vec![0u8; 4096];
    let first_msg: ServerMessage = loop {
        let n = recv_stream
            .read(&mut read_buf)
            .await
            .map_err(|e| ClientError::Quic(e.to_string()))?
            .ok_or(ClientError::Closed)?;
        frame_buf.extend_from_slice(&read_buf[..n]);

        match decode_message::<ServerMessage>(&mut frame_buf) {
            Ok(msg) => break msg,
            Err(CodecError::Incomplete { .. }) => continue,
            Err(e) => return Err(e.into()),
        }
    };

    let (user_id, session_peer_id, channels, initial_state) = match first_msg {
        ServerMessage::Authenticated {
            user_id,
            session_peer_id,
            channels,
            initial_state,
        } => (user_id, session_peer_id, channels, initial_state),
        ServerMessage::Error { code, message } => {
            return Err(ClientError::AuthRejected { code, message });
        }
        other => return Err(ClientError::UnexpectedMessage(format!("{other:?}"))),
    };
    info!(
        "QUIC authenticated! Session peer ID: {}, User ID: {}",
        session_peer_id, user_id
    );

    let (event_tx, event_rx) = mpsc::channel::<SessionEvent>(EVENT_QUEUE_CAPACITY);
    let (control_tx, mut control_rx) = mpsc::channel::<ClientMessage>(128);

    // Task 1: Outgoing Control Stream Sender
    tokio::spawn(async move {
        while let Some(msg) = control_rx.recv().await {
            match encode_message(&msg) {
                Ok(bytes) => {
                    if let Err(e) = send_stream.write_all(&bytes).await {
                        error!("Failed to write control message: {}", e);
                        break;
                    }
                }
                Err(e) => {
                    error!("Failed to encode control message: {}", e);
                }
            }
        }
        debug!("Control send loop terminated");
    });

    // Task 2: Incoming Control Stream Receiver
    let control_events = event_tx.clone();
    let voice_ack = VoiceAck(tokio::sync::broadcast::channel(8).0);
    let room_result = voice_ack.clone();
    let reader_conn = connection.clone();
    tokio::spawn(async move {
        let mut chunk_buf = vec![0u8; 4096];
        loop {
            // Decode everything already buffered first: frames may have arrived in the same
            // read as the `Authenticated` response.
            loop {
                match decode_message::<ServerMessage>(&mut frame_buf) {
                    Ok(msg) => {
                        match &msg {
                            ServerMessage::UserJoinedVoice { peer_id, channel_id, .. } if *peer_id == session_peer_id => {
                                let _ = room_result.0.send(Some(*channel_id));
                            }
                            ServerMessage::Error { code: 429, message } if message.ends_with("too many room joins") => {
                                let _ = room_result.0.send(None);
                            }
                            ServerMessage::Error { code: 404, message } if message == "Voice room unavailable" => {
                                let _ = room_result.0.send(None);
                            }
                            _ => {}
                        }
                        if control_events.send(SessionEvent::Control(msg)).await.is_err() {
                            return;
                        }
                    }
                    Err(CodecError::Incomplete { .. }) => break,
                    Err(e) => {
                        // The stream is out of sync; every later frame would be garbage.
                        error!("Decode error on control stream: {}", e);
                        reader_conn.close(0u32.into(), b"control stream corrupt");
                        let _ = control_events
                            .send(SessionEvent::ConnectionLost(format!("Corrupt control stream: {e}")))
                            .await;
                        return;
                    }
                }
            }

            match recv_stream.read(&mut chunk_buf).await {
                Ok(Some(n)) => frame_buf.extend_from_slice(&chunk_buf[..n]),
                Ok(None) => {
                    info!("Control stream reached EOF");
                    let _ = control_events
                        .send(SessionEvent::ConnectionLost("Stream closed by server".to_string()))
                        .await;
                    break;
                }
                Err(e) => {
                    error!("Control stream read error: {}", e);
                    let _ = control_events.send(SessionEvent::ConnectionLost(e.to_string())).await;
                    break;
                }
            }
        }
    });

    // Task 3: Background Ping keepalive
    let ping_tx = control_tx.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(PING_INTERVAL).await;
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            if ping_tx.send(ClientMessage::Ping { timestamp: now }).await.is_err() {
                break;
            }
        }
    });

    // Task 4: Incoming Media Datagrams
    let conn_dgram = connection.clone();
    let dgram_events = event_tx.clone();
    tokio::spawn(async move {
        loop {
            match conn_dgram.read_datagram().await {
                Ok(bytes) => match dgram_events.try_send(SessionEvent::Datagram(bytes)) {
                    Ok(()) => {}
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        debug!("Session event queue full, dropping datagram");
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => break,
                },
                Err(e) => {
                    debug!("Datagram read loop ended: {}", e);
                    break;
                }
            }
        }
    });

    // Task 5: Incoming Uni-Streams (VideoKey frames). Each stream is read on its own task so a
    // stalled sender cannot hold up the next key frame.
    let conn_uni = connection.clone();
    let uni_events = event_tx;
    tokio::spawn(async move {
        loop {
            match conn_uni.accept_uni().await {
                Ok(mut recv) => {
                    let events = uni_events.clone();
                    tokio::spawn(async move {
                        let mut hdr_bytes = [0u8; MEDIA_HEADER_SIZE];
                        if recv.read_exact(&mut hdr_bytes).await.is_err() {
                            return;
                        }
                        let Ok(header) = MediaHeader::from_slice(&hdr_bytes) else {
                            return;
                        };
                        if events.send(SessionEvent::UniStreamStarted { header }).await.is_err() {
                            return;
                        }
                        if let Ok(payload) = recv.read_to_end(MAX_KEYFRAME_BYTES).await {
                            let event = SessionEvent::UniStream { header, payload: Bytes::from(payload) };
                            let _ = events.send(event).await;
                        }
                    });
                }
                Err(e) => {
                    debug!("Uni-stream receiver ended: {}", e);
                    break;
                }
            }
        }
    });

    Ok((
        Session {
            connection,
            control_tx,
            voice_ack,
            user_id,
            session_peer_id,
            channels,
            initial_state,
        },
        event_rx,
    ))
}

/// Retry delays for [`reconnect_with_backoff`]: doubling from `initial` up to `max`.
#[derive(Debug, Clone, Copy)]
pub struct Backoff {
    pub initial: Duration,
    pub max: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self {
            initial: Duration::from_secs(1),
            max: Duration::from_secs(30),
        }
    }
}

/// Keep trying to [`connect`] until it succeeds. Errors that a retry cannot fix
/// (rejected token, unknown or changed server certificate) are returned immediately.
pub async fn reconnect_with_backoff(
    params: ConnectParams,
    fingerprints: Arc<DashMap<String, String>>,
    backoff: Backoff,
) -> Result<(Session, mpsc::Receiver<SessionEvent>), ClientError> {
    reconnect_with_progress(params, fingerprints, backoff, Arc::new(tokio::sync::Notify::new()), |_, _| {}).await
}

/// Like [`reconnect_with_backoff`], and tells `on_retry(attempt, wait)` before each pause
/// (`attempt` counts failed tries from 1) so the UI can show "retrying in 4 s".
/// A `wake` notification (PC woke from sleep, "Retry now") cuts the pause short and
/// restarts the backoff from its initial delay.
pub async fn reconnect_with_progress(
    params: ConnectParams,
    fingerprints: Arc<DashMap<String, String>>,
    backoff: Backoff,
    wake: Arc<tokio::sync::Notify>,
    mut on_retry: impl FnMut(u32, Duration),
) -> Result<(Session, mpsc::Receiver<SessionEvent>), ClientError> {
    let mut delay = backoff.initial;
    let mut attempt = 0u32;
    loop {
        match connect(params.clone(), fingerprints.clone()).await {
            Ok(connected) => return Ok(connected),
            Err(
                e @ (ClientError::AuthRejected { .. }
                | ClientError::UntrustedServer { .. }
                | ClientError::FingerprintMismatch { .. }),
            ) => return Err(e),
            Err(e) => {
                attempt += 1;
                info!("Reconnect to {} failed ({e}); retrying in {delay:?}", params.quic_addr);
                on_retry(attempt, delay);
                tokio::select! {
                    _ = tokio::time::sleep(delay) => { delay = (delay * 2).min(backoff.max); }
                    _ = wake.notified() => { delay = backoff.initial; }
                }
            }
        }
    }
}
