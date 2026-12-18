//! Events: the client event stream (step 3.06, ADR-0026). A pull cursor over
//! the transactional outbox — clients resume from the `next_cursor` of their
//! last page, so delivery is at-least-once and loses nothing across a crash.

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use mezgeb_engine::events_after;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::common::{ApiResult, connection};
use crate::AppState;
use crate::auth::scope::{Auth, EntriesRead};
use crate::http::extract::QueryParams;
use crate::http::pagination::limit;
use crate::http::reply::json_response;
use crate::problem::ApiError;
use crate::wire::format_time;

pub(super) fn router() -> Router<AppState> {
    Router::new().route("/v1/events", get(list_events))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EventsQuery {
    /// Return events after this cursor; omit to start from the beginning.
    after: Option<u64>,
    /// Only events that touched this account.
    account: Option<String>,
    limit: Option<i64>,
}

async fn list_events(
    State(state): State<AppState>,
    Auth(_caller, _): Auth<EntriesRead>,
    QueryParams(query): QueryParams<EventsQuery>,
) -> ApiResult {
    let account = query
        .account
        .as_deref()
        .map(|a| Uuid::parse_str(a).map_err(|_| ApiError::invalid("/query/account", "not a UUID")))
        .transpose()?;
    let limit = limit(query.limit)?;
    let mut conn = connection(&state).await?;
    let page = events_after(&mut conn, query.after, account, limit).await?;
    let items: Vec<Value> = page
        .events
        .iter()
        .map(|e| {
            json!({
                "cursor": e.cursor,
                "event_id": e.event_id.to_string(),
                "type": e.event_type,
                "entry": e.entry.to_string(),
                "chain_position": e.chain_position,
                "accounts": e.account_ids.iter().map(Uuid::to_string).collect::<Vec<_>>(),
                "recorded_at": format_time(e.recorded_at),
                "payload": serde_json::from_str::<Value>(&e.payload).unwrap_or(Value::Null),
            })
        })
        .collect();
    Ok(json_response(
        StatusCode::OK,
        json!({
            "items": items,
            "next_cursor": page.next,
        }),
    ))
}
