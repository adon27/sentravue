//! Events and alarms.

use serde_json::json;

use super::{audit_ok, channel_scope, permit, session, session_passive};
use crate::app::Core;
use crate::error::{AppError, AppResult};
use crate::events::{Event, EventCounts, EventFilter};
use crate::security::permissions as p;

/// Lists events. Users restricted to certain channels see only events of
/// those channels.
pub async fn list_events(core: &Core, token: &str, filter: EventFilter) -> AppResult<Vec<Event>> {
    let s = session_passive(core, token)?;
    permit(core, &s, p::EVENTS_VIEW).await?;
    let scope = channel_scope(core, &s).await?.map(|set| set.into_iter().collect::<Vec<_>>());
    core.events.list(&filter, scope.as_deref()).await
}

pub async fn event_counts(core: &Core, token: &str) -> AppResult<EventCounts> {
    let s = session_passive(core, token)?;
    permit(core, &s, p::EVENTS_VIEW).await?;
    let scope = channel_scope(core, &s).await?.map(|set| set.into_iter().collect::<Vec<_>>());
    core.events.counts_scoped(scope.as_deref()).await
}

pub async fn acknowledge(core: &Core, token: &str, id: i64) -> AppResult<Event> {
    let s = session(core, token)?;
    permit(core, &s, p::EVENTS_ACK).await?;
    // A scoped user may only acknowledge events they can see.
    if let Some(scope) = channel_scope(core, &s).await? {
        let event = core.events.get(id).await?;
        if !event.channel_id.map(|c| scope.contains(&c)).unwrap_or(false) {
            return Err(AppError::not_found("event"));
        }
    }
    let event = core.events.acknowledge(id, s.user_id).await?;
    audit_ok(core, &s, "event.acknowledge", format!("event:{id}"), json!({ "kind": event.kind })).await;
    Ok(event)
}

pub async fn acknowledge_all(core: &Core, token: &str, up_to_id: i64) -> AppResult<u64> {
    acknowledge_matching(core, token, up_to_id, None).await
}

/// Bulk acknowledgement of the open events up to `up_to_id`; with a filter,
/// only the events it matches (what the Events page shows).
pub async fn acknowledge_matching(
    core: &Core,
    token: &str,
    up_to_id: i64,
    filter: Option<EventFilter>,
) -> AppResult<u64> {
    let s = session(core, token)?;
    permit(core, &s, p::EVENTS_ACK).await?;
    // Bulk acknowledgement covers every camera, so it needs unrestricted
    // channel access.
    permit(core, &s, p::CHANNELS_ALL).await?;
    let n = match &filter {
        Some(f) => core.events.acknowledge_matching(s.user_id, up_to_id, f).await?,
        None => core.events.acknowledge_all(s.user_id, up_to_id).await?,
    };
    let filtered = filter
        .as_ref()
        .map(|f| json!({ "kind": f.kind, "severity": f.severity, "search": f.search, "from": f.from, "to": f.to }));
    audit_ok(core, &s, "event.acknowledge_all", "", json!({ "count": n, "up_to_id": up_to_id, "filter": filtered }))
        .await;
    Ok(n)
}
