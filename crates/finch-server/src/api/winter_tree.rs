use axum::{Json, extract::State};
use finch_protocol::models::{WinterOrnament, WinterTreeState};
use serde::Deserialize;
use sqlx::SqlitePool;

use super::auth::{ArcSharedState, AuthUser};
use crate::error::ServerError;

#[derive(Deserialize)]
pub(super) struct Decoration {
    style: String,
}

pub(super) async fn get(
    user: AuthUser,
    State(state): State<ArcSharedState>,
) -> Result<Json<WinterTreeState>, ServerError> {
    tree(&state.pool, &user.user_id.to_string(), None).await
}

pub(super) async fn decorate(
    user: AuthUser,
    State(state): State<ArcSharedState>,
    Json(decoration): Json<Decoration>,
) -> Result<Json<WinterTreeState>, ServerError> {
    if !matches!(
        decoration.style.as_str(),
        "gold" | "berry" | "ice" | "mint" | "star" | "bell"
    ) {
        return Err(ServerError::BadRequest("Unknown ornament style".into()));
    }
    tree(
        &state.pool,
        &user.user_id.to_string(),
        Some(&decoration.style),
    )
    .await
}

async fn tree(
    pool: &SqlitePool,
    user: &str,
    style: Option<&str>,
) -> Result<Json<WinterTreeState>, ServerError> {
    // SQLite's clock is UTC. Take one snapshot for both the write and its response.
    let today: i64 =
        sqlx::query_scalar("SELECT unixepoch()/86400 FROM users WHERE id=? AND banned_at IS NULL")
            .bind(user)
            .fetch_optional(pool)
            .await?
            .ok_or(ServerError::Banned)?;
    if let Some(style) = style {
        sqlx::query(
            "INSERT INTO winter_ornaments(day, user_id, style) VALUES (?, ?, ?)
                     ON CONFLICT(day, user_id) DO NOTHING",
        )
        .bind(today)
        .bind(user)
        .bind(style)
        .execute(pool)
        .await?;
    }
    Ok(Json(snapshot(pool, today).await?))
}

async fn snapshot(pool: &SqlitePool, today: i64) -> Result<WinterTreeState, sqlx::Error> {
    // The season is named after January and starts on November 1 of the previous year.
    let season: i64 = sqlx::query_scalar(
        "SELECT CAST(strftime('%Y', ? * 86400, 'unixepoch', 'start of month', '+2 months') AS INTEGER)"
    ).bind(today).fetch_one(pool).await?;
    let rows = sqlx::query_as::<_, (String, String, i64, String)>(
        "SELECT o.user_id, COALESCE(NULLIF(TRIM(u.display_name), ''), u.username), o.day, o.style
         FROM winter_ornaments o JOIN users u ON u.id=o.user_id
         WHERE u.banned_at IS NULL AND o.day BETWEEN unixepoch(? || '-11-01')/86400 AND ?
         ORDER BY o.day, o.rowid",
    )
    .bind(season - 1)
    .bind(today)
    .fetch_all(pool)
    .await?;
    let ornaments = rows
        .into_iter()
        .map(|(user_id, display_name, day, style)| WinterOrnament {
            user_id,
            display_name,
            day,
            style,
        })
        .collect();
    Ok(WinterTreeState {
        season,
        today,
        ornaments,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn winter_tree_rolls_over_in_november_and_survives_new_year() -> anyhow::Result<()> {
        let pool = crate::db::init_db("sqlite::memory:").await?;
        sqlx::query(
            "INSERT INTO users (id, username, password_hash, display_name, role, created_at)
                     VALUES ('alice','alice','x','Alice','member',0)",
        )
        .execute(&pool)
        .await?;
        for day in [20757, 20758, 20818, 20819] {
            sqlx::query("INSERT INTO winter_ornaments VALUES ('alice', ?, 'star')")
                .bind(day)
                .execute(&pool)
                .await?;
        }
        // Oct 31, Nov 1, Dec 31, Jan 1, next Nov 1.
        for (day, season, count) in [
            (20757, 2026, 1),
            (20758, 2027, 1),
            (20818, 2027, 2),
            (20819, 2027, 3),
            (21123, 2028, 0),
        ] {
            let tree = snapshot(&pool, day).await?;
            assert_eq!(tree.season, season);
            assert_eq!(tree.ornaments.len(), count);
        }
        Ok(())
    }
}
