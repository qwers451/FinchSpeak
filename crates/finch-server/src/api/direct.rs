//! Authenticated one-to-one text messages. The owner always comes from the session.
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::IntoResponse,
};
use finch_protocol::models::{DirectMessage, DirectThread};
use serde::Deserialize;
use sqlx::Row;
use uuid::Uuid;

use super::auth::{ArcSharedState, AuthUser};
use crate::error::ServerError;

#[derive(Deserialize)]
pub(super) struct Page {
    before: Option<i64>,
}

#[derive(Deserialize)]
pub(super) struct NewMessage {
    body: String,
    nonce: Uuid,
}

fn message(row: sqlx::sqlite::SqliteRow) -> DirectMessage {
    DirectMessage {
        id: row.get("id"),
        sender_id: row.get("sender_id"),
        recipient_id: row.get("recipient_id"),
        body: row.get("body"),
        created_at: row.get("created_at"),
    }
}

fn private_json<T: serde::Serialize>(value: T) -> impl IntoResponse {
    ([(header::CACHE_CONTROL, "private, no-store")], Json(value))
}

pub(super) async fn inbox(
    auth: AuthUser,
    State(state): State<ArcSharedState>,
) -> Result<impl IntoResponse, ServerError> {
    let rows = sqlx::query_as::<_, (String, i64, i64)>(
        "SELECT peer_id, last_id, (SELECT COUNT(*) FROM direct_messages
         WHERE sender_id = peer_id AND recipient_id = owner_id AND id > read_id)
         FROM direct_inbox WHERE owner_id = ? ORDER BY last_id DESC",
    )
    .bind(auth.user_id.to_string())
    .fetch_all(&state.pool)
    .await?;
    Ok(private_json(
        rows.into_iter()
            .map(|(peer_id, last_id, unread)| DirectThread {
                peer_id,
                last_id,
                unread,
            })
            .collect::<Vec<_>>(),
    ))
}

pub(super) async fn history(
    auth: AuthUser,
    State(state): State<ArcSharedState>,
    Path(peer): Path<Uuid>,
    Query(page): Query<Page>,
) -> Result<impl IntoResponse, ServerError> {
    let rows = sqlx::query(
        "SELECT * FROM direct_messages WHERE sender_id = ?1 AND recipient_id = ?2 AND id < ?3
         UNION ALL SELECT * FROM direct_messages WHERE sender_id = ?2 AND recipient_id = ?1 AND id < ?3
         ORDER BY id DESC LIMIT 40"
    ).bind(auth.user_id.to_string()).bind(peer.to_string()).bind(page.before.unwrap_or(i64::MAX))
        .fetch_all(&state.pool).await?;
    Ok(private_json(
        rows.into_iter().rev().map(message).collect::<Vec<_>>(),
    ))
}

pub(super) async fn send(
    auth: AuthUser,
    State(state): State<ArcSharedState>,
    Path(peer): Path<Uuid>,
    Json(input): Json<NewMessage>,
) -> Result<impl IntoResponse, ServerError> {
    let body = input.body.trim();
    if peer == auth.user_id
        || body.is_empty()
        || body.chars().count() > crate::quic::MAX_MESSAGE_CHARS
    {
        return Err(ServerError::BadRequest("Invalid direct message".into()));
    }
    state
        .sessions
        .allow_message(auth.user_id)
        .map_err(ServerError::TooManyRequests)?;
    let owner = auth.user_id.to_string();
    let nonce = input.nonce.to_string();
    let peer = peer.to_string();
    let now = super::invites::now_secs();
    let row = sqlx::query(
        "INSERT INTO direct_messages(sender_id, recipient_id, nonce, body, created_at)
         SELECT ?, id, ?, ?, ? FROM users WHERE id = ?
         AND (banned_at IS NULL OR banned_until <= ?)
         ON CONFLICT(sender_id, nonce) DO NOTHING RETURNING *",
    )
    .bind(&owner)
    .bind(&nonce)
    .bind(body)
    .bind(now)
    .bind(&peer)
    .bind(now)
    .fetch_optional(&state.pool)
    .await?;
    // Retry after a lost HTTP response must not create a second message.
    let row = match row {
        Some(row) => row,
        None => sqlx::query("SELECT * FROM direct_messages WHERE sender_id=? AND nonce=? AND recipient_id=? AND body=?")
            .bind(owner).bind(nonce).bind(peer).bind(body).fetch_optional(&state.pool).await?
            .ok_or_else(|| ServerError::NotFound("Message or recipient unavailable".into()))?,
    };
    Ok(private_json(message(row)))
}

pub(super) async fn read(
    auth: AuthUser,
    State(state): State<ArcSharedState>,
    Path((peer, id)): Path<(Uuid, i64)>,
) -> Result<StatusCode, ServerError> {
    sqlx::query(
        "UPDATE direct_inbox SET read_id = max(read_id, min(last_id, ?))
                 WHERE owner_id = ? AND peer_id = ?",
    )
    .bind(id)
    .bind(auth.user_id.to_string())
    .bind(peer.to_string())
    .execute(&state.pool)
    .await?;
    Ok(StatusCode::NO_CONTENT)
}
