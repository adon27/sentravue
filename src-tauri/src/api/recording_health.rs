//! Results of the periodic recording health check (see
//! `crate::recording_health`): which cameras are recording on their
//! recorders and how the recorders' disks are.

use super::{channel_scope, permit, session_passive};
use crate::app::Core;
use crate::error::AppResult;
use crate::recording_health::{report, HealthReport};
use crate::security::permissions as p;

/// The latest check results for the cameras the caller may see. Requires
/// `live.view` or `playback.view`. Read-only and polled by dashboards, so
/// it does not postpone the idle lock.
pub async fn recording_health(core: &Core, token: &str) -> AppResult<HealthReport> {
    let s = session_passive(core, token)?;
    if !(s.has(p::LIVE_VIEW) || s.has(p::PLAYBACK_VIEW)) {
        // Records the refusal and returns Forbidden.
        permit(core, &s, p::PLAYBACK_VIEW).await?;
    }
    let scope = channel_scope(core, &s).await?;
    report(core, scope.as_ref()).await
}
