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
    _user: AuthUser,
    Query(query): Query<ActivityQuery>,
    State(state): State<ArcSharedState>,
) -> Result<Json<Vec<MemberActivitySummary>>, ServerError> {
    let days = match query.period.as_deref().unwrap_or("7") {
        "7" => Some(7),
        "30" => Some(30),
        "all" => None,
        _ => return Err(ServerError::BadRequest("Unknown activity period".into())),
    };
    Ok(Json(state.sessions.member_activity.summary(&state.pool, days).await?))
}
