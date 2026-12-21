use axum::{Json, extract::{Query, State}};
use finch_protocol::models::MemberActivitySummary;
use serde::Deserialize;

use super::auth::{ArcSharedState, AuthUser};
use crate::error::ServerError;

#[derive(Deserialize)]
pub(super) struct ActivityQuery {
    period: Option<String>,
}

pub(super) async fn summary(
    user: AuthUser,
    Query(query): Query<ActivityQuery>,
    State(state): State<ArcSharedState>,
) -> Result<Json<Vec<MemberActivitySummary>>, ServerError> {
    let days = match query.period.as_deref().unwrap_or("7") {
        "7" => Some(7),
        "30" => Some(30),
        "all" => None,
        "year" => {
            let (year, days): (i64, i64) = sqlx::query_as(
                "SELECT CAST(strftime('%Y','now') AS INTEGER), CAST(strftime('%j','now') AS INTEGER)"
            ).fetch_one(&state.pool).await?;
            let mut members = state.sessions.member_activity.summary(&state.pool, Some(days)).await?;
            members.retain(|member| member.user_id == user.user_id.to_string());
            if let Some(member) = members.first_mut() {
                member.recap = Some(crate::member_activity::recap(&state.pool, &member.user_id, year).await?);
            }
            return Ok(Json(members));
        }
        _ => return Err(ServerError::BadRequest("Unknown activity period".into())),
    };
    Ok(Json(state.sessions.member_activity.summary(&state.pool, days).await?))
}
