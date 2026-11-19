//! Live surveillance: camera tree, stream tickets, statistics and layouts.

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{audit_ok, channel_scope, permit, permit_channel, session, session_passive};
use crate::app::Core;
use crate::db::now;
use crate::devices::model::DeviceGroup;
use crate::devices::repo;
use crate::error::{AppError, AppResult};
use crate::security::permissions as p;
use crate::stream::types::{StreamKey, StreamProfile, StreamStats};

/// Why Live View does not dial a channel the recorder reports as empty.
pub const NO_CAMERA: &str = "no camera is connected to this recorder channel";

#[derive(Debug, Serialize)]
pub struct TreeDevice {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub group_id: Option<i64>,
    pub status: String,
    pub enabled: bool,
}

#[derive(Debug, Serialize)]
pub struct TreeChannel {
    pub id: i64,
    pub device_id: i64,
    pub channel_number: i64,
    pub name: String,
    pub status: String,
    pub enabled: bool,
    pub ptz_capable: bool,
    pub has_sub_stream: bool,
    /// The camera's own place; `None` means it shows under its recorder's group.
    pub group_id: Option<i64>,
    /// The recorder reports no camera behind this channel (`status` is then
    /// "no_camera").
    pub no_camera: bool,
}

#[derive(Debug, Serialize)]
pub struct CameraTree {
    pub groups: Vec<DeviceGroup>,
    pub devices: Vec<TreeDevice>,
    pub channels: Vec<TreeChannel>,
}

/// Cameras the caller may view. Contains no addresses or credentials, so
/// it is safe for operators who lack inventory access.
pub async fn camera_tree(core: &Core, token: &str) -> AppResult<CameraTree> {
    let s = session_passive(core, token)?;
    permit(core, &s, p::LIVE_VIEW).await?;
    let scope = channel_scope(core, &s).await?;
    let all_devices = repo::list_devices(&core.db).await?;
    let drivers: std::collections::HashMap<i64, &str> = all_devices.iter().map(|d| (d.id, d.driver.as_str())).collect();
    let channels: Vec<TreeChannel> = repo::list_channels(&core.db, None)
        .await?
        .into_iter()
        .filter(|c| scope.as_ref().map(|set| set.contains(&c.id)).unwrap_or(true))
        .map(|c| TreeChannel {
            // Offered for PTZ exactly when PTZ commands would reach it.
            ptz_capable: super::ptz::route(&c, drivers.get(&c.device_id).copied().unwrap_or("")).is_ok(),
            id: c.id,
            device_id: c.device_id,
            channel_number: c.channel_number,
            name: c.name,
            status: if c.no_camera { "no_camera".into() } else { c.status },
            enabled: c.enabled,
            has_sub_stream: !c.sub_stream_url.is_empty(),
            no_camera: c.no_camera,
            group_id: c.group_id,
        })
        .collect();
    let device_ids: std::collections::HashSet<i64> = channels.iter().map(|c| c.device_id).collect();
    let devices: Vec<TreeDevice> = all_devices
        .into_iter()
        // Scoped users only see devices that carry a channel they may view.
        .filter(|d| scope.is_none() || device_ids.contains(&d.id))
        .map(|d| TreeDevice {
            id: d.id,
            name: d.name,
            kind: d.kind,
            group_id: d.group_id,
            status: d.status,
            enabled: d.enabled,
        })
        .collect();
    Ok(CameraTree { groups: repo::list_groups(&core.db).await?, devices, channels })
}

#[derive(Debug, Serialize)]
pub struct StreamTicket {
    /// WebSocket address of the media plane, including a single-use ticket.
    pub url: String,
    pub channel_id: i64,
    pub profile: StreamProfile,
}

/// Authorises the caller to open one live stream connection.
pub async fn open_stream(core: &Core, token: &str, channel_id: i64, profile: StreamProfile) -> AppResult<StreamTicket> {
    let s = session(core, token)?;
    permit_channel(core, &s, p::LIVE_VIEW, channel_id).await?;
    let channel = repo::get_channel(&core.db, channel_id).await?;
    if !channel.enabled {
        return Err(AppError::invalid("channel is disabled"));
    }
    if channel.no_camera {
        return Err(AppError::invalid(NO_CAMERA));
    }
    let key = StreamKey { channel_id, profile, playback: 0 };
    let ticket = core.streams.issue_ticket_for(key, token);
    Ok(StreamTicket { url: format!("ws://127.0.0.1:{}/stream?ticket={ticket}", core.media_port), channel_id, profile })
}

/// Forces an immediate reconnection attempt for a channel.
pub async fn retry_stream(core: &Core, token: &str, channel_id: i64) -> AppResult<()> {
    let s = session(core, token)?;
    permit_channel(core, &s, p::LIVE_VIEW, channel_id).await?;
    core.streams.restart_channel(channel_id);
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct EngineStats {
    pub viewers: usize,
    pub max_viewers: usize,
    pub sessions: usize,
    pub total_bitrate_kbps: u64,
    pub streams: Vec<StreamStats>,
}

pub async fn stream_stats(core: &Core, token: &str) -> AppResult<EngineStats> {
    let s = session_passive(core, token)?;
    permit(core, &s, p::LIVE_VIEW).await?;
    let scope = channel_scope(core, &s).await?;
    let all = core.streams.stats();
    let total_bitrate_kbps = all.iter().map(|st| st.bitrate_kbps as u64).sum();
    let streams =
        all.into_iter().filter(|st| scope.as_ref().map(|set| set.contains(&st.channel_id)).unwrap_or(true)).collect();
    Ok(EngineStats {
        viewers: core.streams.viewer_count(),
        max_viewers: core.streams.max_viewers(),
        sessions: core.streams.session_count(),
        total_bitrate_kbps,
        streams,
    })
}

// ---- layouts ---------------------------------------------------------------

/// Largest grid dimension offered for a custom layout. This bounds one
/// window's tile grid; it is unrelated to how many cameras are registered.
pub const MAX_GRID: i64 = 16;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Tile {
    pub index: i64,
    pub channel_id: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct Layout {
    pub id: i64,
    pub name: String,
    pub rows: i64,
    pub cols: i64,
    pub tiles: Vec<Tile>,
    pub is_favorite: bool,
    pub is_shared: bool,
    pub sort_order: i64,
}

#[derive(Debug, Deserialize)]
pub struct LayoutInput {
    pub name: String,
    pub rows: i64,
    pub cols: i64,
    #[serde(default)]
    pub tiles: Vec<Tile>,
    #[serde(default)]
    pub is_favorite: bool,
    #[serde(default)]
    pub is_shared: bool,
}

#[derive(sqlx::FromRow)]
struct LayoutRow {
    id: i64,
    user_id: Option<i64>,
    name: String,
    rows: i64,
    cols: i64,
    tiles: String,
    is_favorite: bool,
    sort_order: i64,
}

impl LayoutRow {
    fn into_layout(self) -> Layout {
        Layout {
            id: self.id,
            name: self.name,
            rows: self.rows,
            cols: self.cols,
            tiles: serde_json::from_str(&self.tiles).unwrap_or_default(),
            is_favorite: self.is_favorite,
            is_shared: self.user_id.is_none(),
            sort_order: self.sort_order,
        }
    }
}

fn validate_layout(input: &LayoutInput) -> AppResult<(String, String)> {
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(AppError::invalid("layout name must be 1-64 characters"));
    }
    if !(1..=MAX_GRID).contains(&input.rows) || !(1..=MAX_GRID).contains(&input.cols) {
        return Err(AppError::invalid(format!("layout grid must be between 1x1 and {MAX_GRID}x{MAX_GRID}")));
    }
    let cells = input.rows * input.cols;
    let mut seen = std::collections::HashSet::new();
    for t in &input.tiles {
        if !(0..cells).contains(&t.index) || !seen.insert(t.index) {
            return Err(AppError::invalid("layout has an invalid or duplicate tile position"));
        }
    }
    let tiles = serde_json::to_string(&input.tiles).map_err(|e| AppError::internal(e.to_string()))?;
    Ok((name.to_string(), tiles))
}

/// The caller's own layouts plus shared layouts. Channels the caller may
/// not view are removed from shared layouts.
pub async fn list_layouts(core: &Core, token: &str) -> AppResult<Vec<Layout>> {
    let s = session_passive(core, token)?;
    permit(core, &s, p::LIVE_VIEW).await?;
    let scope = channel_scope(core, &s).await?;
    let rows: Vec<LayoutRow> = sqlx::query_as(
        "SELECT id, user_id, name, rows, cols, tiles, is_favorite, sort_order FROM layouts \
         WHERE user_id = ? OR user_id IS NULL ORDER BY sort_order, name COLLATE NOCASE",
    )
    .bind(s.user_id)
    .fetch_all(&core.db)
    .await?;
    Ok(rows
        .into_iter()
        .map(LayoutRow::into_layout)
        .map(|mut l| {
            if let Some(set) = &scope {
                for t in &mut l.tiles {
                    if t.channel_id.map(|c| !set.contains(&c)).unwrap_or(false) {
                        t.channel_id = None;
                    }
                }
            }
            l
        })
        .collect())
}

async fn owned_layout(core: &Core, s: &crate::security::session::Session, id: i64) -> AppResult<LayoutRow> {
    let row: Option<LayoutRow> = sqlx::query_as(
        "SELECT id, user_id, name, rows, cols, tiles, is_favorite, sort_order FROM layouts WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(&core.db)
    .await?;
    let row = row.ok_or_else(|| AppError::not_found("layout"))?;
    match row.user_id {
        Some(owner) if owner == s.user_id => Ok(row),
        None => {
            permit(core, s, p::LAYOUTS_SHARED).await?;
            Ok(row)
        }
        // Another user's private layout is indistinguishable from a
        // missing one.
        Some(_) => Err(AppError::not_found("layout")),
    }
}

pub async fn save_layout(core: &Core, token: &str, id: Option<i64>, input: LayoutInput) -> AppResult<i64> {
    let s = session(core, token)?;
    permit(core, &s, p::LIVE_VIEW).await?;
    let (name, tiles) = validate_layout(&input)?;
    if input.is_shared {
        permit(core, &s, p::LAYOUTS_SHARED).await?;
    }
    let owner = if input.is_shared { None } else { Some(s.user_id) };
    let t = now();
    let id = match id {
        Some(id) => {
            owned_layout(core, &s, id).await?;
            sqlx::query(
                "UPDATE layouts SET user_id = ?, name = ?, rows = ?, cols = ?, tiles = ?, is_favorite = ?, updated_at = ? WHERE id = ?",
            )
            .bind(owner)
            .bind(&name)
            .bind(input.rows)
            .bind(input.cols)
            .bind(&tiles)
            .bind(input.is_favorite)
            .bind(&t)
            .bind(id)
            .execute(&core.db)
            .await?;
            id
        }
        None => {
            let next: i64 =
                sqlx::query_scalar("SELECT COALESCE(MAX(sort_order), 0) + 1 FROM layouts").fetch_one(&core.db).await?;
            sqlx::query(
                "INSERT INTO layouts (user_id, name, rows, cols, tiles, is_favorite, sort_order, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(owner)
            .bind(&name)
            .bind(input.rows)
            .bind(input.cols)
            .bind(&tiles)
            .bind(input.is_favorite)
            .bind(next)
            .bind(&t)
            .bind(&t)
            .execute(&core.db)
            .await?
            .last_insert_rowid()
        }
    };
    if input.is_shared {
        audit_ok(core, &s, "config.shared_layout_saved", format!("layout:{id}"), json!({ "name": name })).await;
    }
    Ok(id)
}

pub async fn delete_layout(core: &Core, token: &str, id: i64) -> AppResult<()> {
    let s = session(core, token)?;
    permit(core, &s, p::LIVE_VIEW).await?;
    let row = owned_layout(core, &s, id).await?;
    sqlx::query("DELETE FROM layouts WHERE id = ?").bind(id).execute(&core.db).await?;
    if row.user_id.is_none() {
        audit_ok(core, &s, "config.shared_layout_deleted", format!("layout:{id}"), json!({ "name": row.name })).await;
    }
    Ok(())
}

/// Stores a new display order. Only layouts the caller may edit are
/// affected; other ids are ignored.
pub async fn reorder_layouts(core: &Core, token: &str, ids: Vec<i64>) -> AppResult<()> {
    let s = session(core, token)?;
    permit(core, &s, p::LIVE_VIEW).await?;
    if ids.len() > 10_000 {
        return Err(AppError::invalid("too many layouts"));
    }
    let can_shared = s.has(p::LAYOUTS_SHARED);
    let mut tx = core.db.begin_with("BEGIN IMMEDIATE").await?;
    for (position, id) in ids.iter().enumerate() {
        sqlx::query("UPDATE layouts SET sort_order = ? WHERE id = ? AND (user_id = ? OR (user_id IS NULL AND ?))")
            .bind(position as i64)
            .bind(id)
            .bind(s.user_id)
            .bind(can_shared)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

// ---- per-user preferences ----------------------------------------------------

/// Preference keys a client may store. Values are opaque JSON text owned by
/// the UI; they live in the database so that they follow the user and are
/// replaced together with it on restore.
const PREFERENCE_KEYS: &[&str] = &["live.working_layout"];
const PREFERENCE_MAX_BYTES: usize = 64 * 1024;

pub async fn get_preference(core: &Core, token: &str, key: &str) -> AppResult<Option<String>> {
    let s = session_passive(core, token)?;
    if !PREFERENCE_KEYS.contains(&key) {
        return Err(AppError::invalid("unknown preference"));
    }
    Ok(sqlx::query_scalar("SELECT value FROM user_preferences WHERE user_id = ? AND key = ?")
        .bind(s.user_id)
        .bind(key)
        .fetch_optional(&core.db)
        .await?)
}

pub async fn set_preference(core: &Core, token: &str, key: &str, value: &str) -> AppResult<()> {
    let s = session_passive(core, token)?;
    if !PREFERENCE_KEYS.contains(&key) {
        return Err(AppError::invalid("unknown preference"));
    }
    if value.len() > PREFERENCE_MAX_BYTES || serde_json::from_str::<serde_json::Value>(value).is_err() {
        return Err(AppError::invalid("preference value must be JSON of at most 64 KB"));
    }
    sqlx::query(
        "INSERT INTO user_preferences (user_id, key, value) VALUES (?, ?, ?)          ON CONFLICT(user_id, key) DO UPDATE SET value = excluded.value",
    )
    .bind(s.user_id)
    .bind(key)
    .bind(value)
    .execute(&core.db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::devices::tests::input as device_input;
    use super::super::testkit::*;
    use super::*;
    use crate::devices::model::ChannelInput;

    async fn two_channels(f: &Fixture) -> (i64, i64) {
        let d = repo::create_device(&f.core.db, device_input("NVR", "192.0.2.60", "rtsp")).await.unwrap();
        let mut ids = Vec::new();
        for n in 1..=2 {
            let c = repo::create_channel(
                &f.core.db,
                d.id,
                ChannelInput {
                    channel_number: n,
                    name: format!("Cam {n}"),
                    enabled: true,
                    main_stream_url: format!("rtsp://192.0.2.60:554/{n}"),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            ids.push(c.id);
        }
        (ids[0], ids[1])
    }

    #[tokio::test]
    async fn scoped_user_sees_and_opens_only_granted_channels() {
        let f = fixture().await;
        let (a, b) = two_channels(&f).await;
        let guard = f.user_with("guard", &[p::LIVE_VIEW], &[a]).await;
        let tree = camera_tree(&f.core, &guard.token).await.unwrap();
        assert_eq!(tree.channels.iter().map(|c| c.id).collect::<Vec<_>>(), vec![a]);
        // The tree never exposes addresses or credentials.
        let json = serde_json::to_string(&tree).unwrap();
        assert!(!json.contains("rtsp://") && !json.contains("192.0.2.60") && !json.contains("device-secret"));

        assert!(open_stream(&f.core, &guard.token, a, StreamProfile::Sub).await.is_ok());
        let denied = open_stream(&f.core, &guard.token, b, StreamProfile::Sub).await;
        assert!(matches!(denied, Err(AppError::NotFound(_))), "must look like a missing channel");
        assert!(matches!(
            open_stream(&f.core, &guard.token, 424242, StreamProfile::Sub).await,
            Err(AppError::NotFound(_))
        ));

        let admin_tree = camera_tree(&f.core, &f.admin.token).await.unwrap();
        assert_eq!(admin_tree.channels.len(), 2);
    }

    /// The PTZ page and Live View's right-click PTZ list the cameras whose
    /// `ptz_capable` flag the tree reports: true exactly when PTZ commands
    /// would reach the camera (ONVIF profile, or a Dahua channel marked PTZ).
    #[tokio::test]
    async fn tree_marks_ptz_cameras_that_commands_can_reach() {
        let f = fixture().await;
        let mut expected = Vec::new();
        for (driver, ptz, token, offered) in [
            ("dahua", true, "", true),
            ("dahua", false, "", false),
            ("dahua", true, "Profile_1", true),
            ("onvif", true, "Profile_1", true),
            ("onvif", true, "", false),
            ("onvif", false, "Profile_1", false),
            ("hikvision", true, "", false),
            ("rtsp", true, "", false),
        ] {
            let host = format!("192.0.2.{}", 61 + expected.len());
            let d = repo::create_device(&f.core.db, device_input("D", &host, driver)).await.unwrap();
            let c = repo::create_channel(
                &f.core.db,
                d.id,
                ChannelInput {
                    channel_number: 1,
                    name: format!("{driver} {ptz} {token}"),
                    onvif_main_token: token.into(),
                    ptz_capable: ptz,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            expected.push((c.id, offered));
        }
        let tree = camera_tree(&f.core, &f.admin.token).await.unwrap();
        for (id, offered) in expected {
            let c = tree.channels.iter().find(|c| c.id == id).unwrap();
            assert_eq!(c.ptz_capable, offered, "{}", c.name);
        }
    }

    #[tokio::test]
    async fn user_without_live_permission_gets_no_ticket() {
        let f = fixture().await;
        let (a, _) = two_channels(&f).await;
        let clerk = f.user_with("clerk", &[p::EVENTS_VIEW], &[a]).await;
        assert!(matches!(
            open_stream(&f.core, &clerk.token, a, StreamProfile::Main).await,
            Err(AppError::Forbidden(_))
        ));
        assert!(matches!(camera_tree(&f.core, &clerk.token).await, Err(AppError::Forbidden(_))));
        assert!(matches!(open_stream(&f.core, "bogus", a, StreamProfile::Main).await, Err(AppError::Unauthenticated)));
    }

    #[tokio::test]
    async fn ticket_is_bound_to_the_requested_stream() {
        let f = fixture().await;
        let (a, _) = two_channels(&f).await;
        let t = open_stream(&f.core, &f.admin.token, a, StreamProfile::Main).await.unwrap();
        assert!(t.url.starts_with("ws://127.0.0.1:"));
        let ticket = t.url.rsplit_once("ticket=").unwrap().1;
        let key = f.core.streams.redeem_ticket(ticket).unwrap();
        assert_eq!(key, StreamKey { channel_id: a, profile: StreamProfile::Main, playback: 0 });
    }

    #[tokio::test]
    async fn disabled_channel_cannot_be_opened() {
        let f = fixture().await;
        let (a, _) = two_channels(&f).await;
        sqlx::query("UPDATE channels SET enabled = 0 WHERE id = ?").bind(a).execute(&f.core.db).await.unwrap();
        assert!(open_stream(&f.core, &f.admin.token, a, StreamProfile::Main).await.is_err());
    }

    fn layout(name: &str, shared: bool, tiles: Vec<Tile>) -> LayoutInput {
        LayoutInput { name: name.into(), rows: 2, cols: 2, tiles, is_favorite: false, is_shared: shared }
    }

    #[tokio::test]
    async fn layouts_are_private_unless_shared() {
        let f = fixture().await;
        let (a, b) = two_channels(&f).await;
        let guard = f.user_with("guard", &[p::LIVE_VIEW], &[a]).await;
        let other = f.user_with("other", &[p::LIVE_VIEW], &[a]).await;

        let mine = save_layout(
            &f.core,
            &guard.token,
            None,
            layout("Mine", false, vec![Tile { index: 0, channel_id: Some(a) }]),
        )
        .await
        .unwrap();
        assert_eq!(list_layouts(&f.core, &guard.token).await.unwrap().len(), 1);
        assert!(list_layouts(&f.core, &other.token).await.unwrap().is_empty());
        // Another user can neither edit nor delete it.
        assert!(save_layout(&f.core, &other.token, Some(mine), layout("Hijack", false, vec![])).await.is_err());
        assert!(delete_layout(&f.core, &other.token, mine).await.is_err());
        // Sharing needs a permission.
        assert!(matches!(
            save_layout(&f.core, &guard.token, None, layout("Wall", true, vec![])).await,
            Err(AppError::Forbidden(_))
        ));

        // A shared layout is visible to all, minus channels outside scope.
        let tiles = vec![Tile { index: 0, channel_id: Some(a) }, Tile { index: 1, channel_id: Some(b) }];
        save_layout(&f.core, &f.admin.token, None, layout("Wall", true, tiles)).await.unwrap();
        let seen = list_layouts(&f.core, &guard.token).await.unwrap();
        let wall = seen.iter().find(|l| l.name == "Wall").unwrap();
        assert!(wall.is_shared);
        assert_eq!(wall.tiles[0].channel_id, Some(a));
        assert_eq!(wall.tiles[1].channel_id, None, "out-of-scope channel is hidden");
        assert!(delete_layout(&f.core, &guard.token, wall.id).await.is_err());
    }

    #[tokio::test]
    async fn preferences_are_per_user_validated_and_bounded() {
        let f = fixture().await;
        let other = f.user_with("other", &[p::LIVE_VIEW], &[]).await;
        let key = "live.working_layout";
        assert_eq!(get_preference(&f.core, &f.admin.token, key).await.unwrap(), None);
        set_preference(&f.core, &f.admin.token, key, r#"{"rows":2}"#).await.unwrap();
        set_preference(&f.core, &f.admin.token, key, r#"{"rows":3}"#).await.unwrap();
        assert_eq!(get_preference(&f.core, &f.admin.token, key).await.unwrap().as_deref(), Some(r#"{"rows":3}"#));
        assert_eq!(get_preference(&f.core, &other.token, key).await.unwrap(), None, "not visible to other users");
        assert!(set_preference(&f.core, &f.admin.token, "ui.anything", "1").await.is_err());
        assert!(set_preference(&f.core, &f.admin.token, key, "not json").await.is_err());
        let huge = format!("\"{}\"", "x".repeat(70_000));
        assert!(set_preference(&f.core, &f.admin.token, key, &huge).await.is_err());
        assert!(get_preference(&f.core, "bogus", key).await.is_err());
    }

    #[tokio::test]
    async fn layout_validation() {
        let f = fixture().await;
        let t = &f.admin.token;
        let mut big = layout("Big", false, vec![]);
        big.rows = 8;
        big.cols = 8;
        assert!(save_layout(&f.core, t, None, big).await.is_ok(), "64-tile layout");
        let mut too_big = layout("Huge", false, vec![]);
        too_big.rows = 100;
        assert!(save_layout(&f.core, t, None, too_big).await.is_err());
        assert!(save_layout(&f.core, t, None, layout("", false, vec![])).await.is_err());
        let dup = vec![Tile { index: 1, channel_id: None }, Tile { index: 1, channel_id: None }];
        assert!(save_layout(&f.core, t, None, layout("Dup", false, dup)).await.is_err());
        let out = vec![Tile { index: 4, channel_id: None }];
        assert!(save_layout(&f.core, t, None, layout("Out", false, out)).await.is_err());
    }

    #[tokio::test]
    async fn rename_reorder_and_favourite() {
        let f = fixture().await;
        let t = &f.admin.token;
        let a = save_layout(&f.core, t, None, layout("A", false, vec![])).await.unwrap();
        let b = save_layout(&f.core, t, None, layout("B", false, vec![])).await.unwrap();
        let mut renamed = layout("A renamed", false, vec![]);
        renamed.is_favorite = true;
        save_layout(&f.core, t, Some(a), renamed).await.unwrap();
        reorder_layouts(&f.core, t, vec![b, a]).await.unwrap();
        let list = list_layouts(&f.core, t).await.unwrap();
        assert_eq!(list.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), vec!["B", "A renamed"]);
        assert!(list[1].is_favorite);
    }
}
