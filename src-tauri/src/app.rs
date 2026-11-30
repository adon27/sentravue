//! Application state and start-up wiring.
//!
//! `Core` contains everything that does not depend on the desktop shell,
//! so integration tests can run the whole backend without a window.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::db::Db;
use crate::devices::onvif::OnvifClient;
use crate::devices::repo;
use crate::error::{AppError, AppResult};
use crate::events::{kind, EventEngine, NewEvent};
use crate::recording::RecordingManager;
use crate::security::audit::Audit;
use crate::security::session::SessionManager;
use crate::security::users;
use crate::settings;
use crate::stream::dvrip::DvripTarget;
use crate::stream::manager::{EngineConfig, StreamManager};
use crate::stream::session::{EngineEvent, Resolver};
use crate::stream::types::{RtspTransport, SessionState, StreamKey, StreamProfile, StreamSource};

#[derive(Debug, Clone)]
pub struct AppPaths {
    /// Shared by every Windows account on the computer.
    pub data_dir: PathBuf,
    pub db_file: PathBuf,
    pub log_dir: PathBuf,
    pub backup_dir: PathBuf,
    pub snapshot_dir: PathBuf,
    pub export_dir: PathBuf,
    /// Private to the Windows account running Sentravue (automatic sign-in).
    pub user_dir: PathBuf,
}

impl AppPaths {
    /// Paths with everything, including the per-account files, under one
    /// folder (tests and `SENTRAVUE_DATA_DIR`).
    pub fn new(data_dir: &Path) -> AppPaths {
        AppPaths::with_user_dir(data_dir, data_dir)
    }

    pub fn with_user_dir(data_dir: &Path, user_dir: &Path) -> AppPaths {
        AppPaths {
            data_dir: data_dir.to_path_buf(),
            db_file: data_dir.join("sentravue.db"),
            log_dir: data_dir.join("logs"),
            backup_dir: data_dir.join("backups"),
            snapshot_dir: data_dir.join("snapshots"),
            export_dir: data_dir.join("exports"),
            user_dir: user_dir.to_path_buf(),
        }
    }

    pub fn ensure(&self) -> AppResult<()> {
        for dir in
            [&self.data_dir, &self.log_dir, &self.backup_dir, &self.snapshot_dir, &self.export_dir, &self.user_dir]
        {
            std::fs::create_dir_all(dir)?;
        }
        Ok(())
    }
}

/// A change of a device's or camera's status, as pushed to the window.
#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct StatusUpdate {
    /// "device" or "channel".
    pub kind: &'static str,
    pub id: i64,
    /// For a channel, its device; for a device, its own id.
    pub device_id: i64,
    /// online, offline, auth_failed, error, unknown.
    pub status: String,
    /// Reason in words (offline reason), empty when online.
    pub detail: String,
    /// RFC 3339 UTC.
    pub at: String,
}

impl Core {
    /// Pushes a status change to the window (no-op when nobody listens).
    pub fn publish_status(&self, kind: &'static str, id: i64, device_id: i64, status: &str, detail: &str) {
        let _ = self.status_updates.send(StatusUpdate {
            kind,
            id,
            device_id,
            status: status.to_string(),
            detail: detail.to_string(),
            at: crate::db::now(),
        });
    }
}

/// Runs a background loop, restarting it after a pause if it panics
/// (ARC-07). A loop that returns normally (the application is closing) is
/// not restarted. The panic itself is written to the log by the panic hook.
pub fn spawn_supervised<F, Fut>(name: &'static str, make: F)
where
    F: Fn() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    tokio::spawn(async move {
        let mut restarts: u32 = 0;
        loop {
            match tokio::spawn(make()).await {
                Ok(()) => return,
                Err(e) if e.is_panic() => {
                    restarts += 1;
                    tracing::error!(task = name, restarts, "background task panicked; restarting it");
                    tokio::time::sleep(SUPERVISED_RESTART_DELAY.saturating_mul(restarts.min(12))).await;
                }
                Err(_) => return, // cancelled
            }
        }
    });
}

const SUPERVISED_RESTART_DELAY: Duration = if cfg!(test) { Duration::from_millis(10) } else { Duration::from_secs(5) };

/// Takes an exclusive lock on the data folder for the life of the process.
///
/// All Windows accounts share one data folder, and the single-instance
/// plugin only sees its own Windows session (its mutex is session-local).
/// Two signed-in accounts (fast user switching, remote desktop) would
/// otherwise run two engines on one database: the second start marks the
/// first one's live recordings as interrupted, and both run schedules and
/// retention. This is a file lock (`LockFileEx` on Windows), released by
/// the operating system when the process ends, even after a crash.
pub fn lock_data_dir(dir: &Path) -> AppResult<std::fs::File> {
    lock_data_dir_waiting(dir, LOCK_WAIT)
}

/// How long a starting copy waits for the lock. A copy restarted by Sentravue
/// itself (after a WebView2 failure) or by Windows starts while the old
/// process is still exiting and releasing it.
const LOCK_WAIT: Duration = Duration::from_secs(5);

pub fn lock_data_dir_waiting(dir: &Path, wait: Duration) -> AppResult<std::fs::File> {
    std::fs::create_dir_all(dir)?;
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    // The lock file cannot be deleted while held (a deleted and re-created
    // lock file would let a second copy in).
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        const FILE_SHARE_WRITE: u32 = 2;
        options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
    }
    let file = options.open(dir.join("sentravue.lock")).map_err(|e| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            AppError::Storage(format!(
                "this Windows account cannot use the data folder {} (check its permissions)",
                dir.display()
            ))
        } else {
            e.into()
        }
    })?;
    let deadline = std::time::Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(250));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(AppError::Conflict(
                    "Sentravue is already running on this computer, possibly in another Windows session. \
                     Close it there first: only one copy may use the shared data folder."
                        .into(),
                ))
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
        }
    }
}

/// The shared per-computer data folder, `%ProgramData%\Sentravue`.
pub fn machine_data_dir() -> PathBuf {
    let base = std::env::var_os("ProgramData")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    base.join("Sentravue")
}

/// Local Windows group whose members may use Sentravue on this computer. The
/// installer creates it and adds the installing account; an administrator
/// adds further operators with
/// `net localgroup "Sentravue Operators" <account> /add`.
pub const OPERATORS_GROUP: &str = "Sentravue Operators";

/// Access control for the shared data folder, applied when Sentravue has to
/// create it itself (normally the installer does): SYSTEM and
/// Administrators full control, the account creating it and the operators
/// group read and write, nobody else, no inherited entries. Other Windows
/// accounts on the computer get no access, because the folder holds the
/// recorder passwords (DPAPI machine scope) and the user database (SEC-03,
/// audit lead sentravue:programdata-acl-...).
#[cfg(windows)]
pub fn secure_shared_dir(dir: &Path) -> AppResult<()> {
    let account = current_account().ok_or_else(|| AppError::internal("the signed-in Windows account is unknown"))?;
    icacls(
        dir,
        &[
            "/inheritance:r".into(),
            "/grant:r".into(),
            "*S-1-5-18:(OI)(CI)F".into(),     // SYSTEM
            "*S-1-5-32-544:(OI)(CI)F".into(), // Administrators
            format!("{account}:(OI)(CI)M"),   // the account creating it
            "/Q".into(),
        ],
    )?;
    // The group exists when the installer ran with administrator rights.
    let _ = icacls(dir, &["/grant:r".into(), format!("{OPERATORS_GROUP}:(OI)(CI)M"), "/Q".into()]);
    Ok(())
}

/// `DOMAIN\user` of the signed-in Windows account.
#[cfg(windows)]
fn current_account() -> Option<String> {
    let user = std::env::var("USERNAME").ok().filter(|u| !u.is_empty())?;
    Some(match std::env::var("USERDOMAIN").ok().filter(|d| !d.is_empty()) {
        Some(domain) => format!("{domain}\\{user}"),
        None => user,
    })
}

#[cfg(windows)]
fn icacls(dir: &Path, args: &[String]) -> AppResult<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // Absolute path: never resolve icacls through PATH.
    let system_root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let exe = PathBuf::from(system_root).join("System32").join("icacls.exe");
    let output = std::process::Command::new(exe).arg(dir).args(args).creation_flags(CREATE_NO_WINDOW).output()?;
    if !output.status.success() {
        return Err(AppError::internal(format!(
            "could not set permissions on {}: {}",
            dir.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}

/// The message shown when this Windows account may not use the shared data
/// folder (it is not in the operators group).
pub fn access_denied_message(dir: &Path) -> String {
    format!(
        "This Windows account is not allowed to use Sentravue on this computer.\n\n\
         The data folder {} is limited to the local group \"{OPERATORS_GROUP}\". \
         Ask an administrator to run:\n\n  net localgroup \"{OPERATORS_GROUP}\" {} /add\n\n\
         then sign out of Windows and back in.",
        dir.display(),
        std::env::var("USERNAME").unwrap_or_else(|_| "<account>".into())
    )
}

#[cfg(not(windows))]
pub fn secure_shared_dir(_dir: &Path) -> AppResult<()> {
    Ok(())
}

/// Name of the note left in the old per-user folder after migration.
pub const MIGRATED_NOTE: &str = "MOVED-TO-PROGRAMDATA.txt";

/// Moves the database of CUL VMS 0.1 (kept per Windows account in
/// `%APPDATA%\<CUL VMS identifier>`, see [`crate::legacy`]) to the shared
/// folder.
///
/// Runs only when the shared folder has no database yet. The copy is made
/// with `VACUUM INTO`, which includes anything still in the old
/// write-ahead log. The old folder is left in place with a note; its
/// snapshots and exports are not moved. Device passwords are re-encrypted
/// for machine scope afterwards by [`Core::start`], which must run as the
/// same Windows account. Returns true when a database was migrated.
pub async fn migrate_legacy_data(legacy_dir: &Path, paths: &AppPaths) -> AppResult<bool> {
    let legacy_db = legacy_dir.join(crate::legacy::DB_FILE);
    if paths.db_file.exists() || !legacy_db.is_file() || legacy_dir == paths.data_dir {
        return Ok(false);
    }
    paths.ensure()?;
    let staging = paths.db_file.with_extension("db.migrating");
    if staging.exists() {
        std::fs::remove_file(&staging)?;
    }
    {
        use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
        let opts = SqliteConnectOptions::new().filename(&legacy_db).create_if_missing(false);
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(opts).await?;
        let dest = staging.to_str().ok_or_else(|| AppError::invalid("data path is not valid UTF-8"))?;
        let copied = sqlx::query("VACUUM INTO ?").bind(dest).execute(&pool).await;
        pool.close().await;
        copied?;
    }
    std::fs::rename(&staging, &paths.db_file)?;

    // The automatic sign-in secret belongs to this account: per-user folder.
    let legacy_secret = legacy_dir.join("autologin.bin");
    let secret = paths.user_dir.join("autologin.bin");
    if legacy_secret.is_file() && !secret.exists() {
        std::fs::copy(&legacy_secret, &secret)?;
    }
    // Backups are single .db files; copy any that are not there yet.
    if let Ok(entries) = std::fs::read_dir(legacy_dir.join("backups")) {
        for entry in entries.flatten() {
            let path = entry.path();
            let is_db = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("db"));
            let dest = paths.backup_dir.join(entry.file_name());
            if is_db && path.is_file() && !dest.exists() {
                std::fs::copy(&path, &dest)?;
            }
        }
    }
    let note = format!(
        "Sentravue data moved to {} on {}.\r\nThis folder is no longer used. Snapshots and exports \
         that were here were not moved; copy any you need, then this folder can be deleted.\r\n",
        paths.data_dir.display(),
        chrono::Local::now().format("%Y-%m-%d %H:%M"),
    );
    std::fs::write(legacy_dir.join(MIGRATED_NOTE), note)?;
    Ok(true)
}

pub struct Core {
    pub db: Db,
    pub paths: AppPaths,
    pub sessions: SessionManager,
    pub audit: Audit,
    pub events: Arc<EventEngine>,
    pub streams: Arc<StreamManager>,
    pub recorder: Arc<RecordingManager>,
    pub media_port: u16,
    pub started: Instant,
    /// Connected ONVIF clients, reused for a short time so that PTZ
    /// commands do not renegotiate on every button press.
    onvif_clients: Mutex<HashMap<i64, (Instant, Arc<OnvifClient>)>>,
    /// Handle to this core, for work that outlives a command call.
    this: std::sync::Weak<Core>,
    /// Serialises channel imports, so an automatic import after adding a
    /// device and a manual probe never write the same channels at once.
    pub import_lock: tokio::sync::Mutex<()>,
    /// Recorders that refused the camera-state request (Dahua
    /// `getCameraState`; a refusal may count as a failed login) or do not
    /// offer it: not asked again until their settings change.
    pub camera_state_skipped: std::sync::Mutex<std::collections::HashSet<i64>>,
    /// Clip exports from recorders (in memory for this run).
    pub exports: crate::api::device_export::Exports,
    /// Result of the start-up H.265 decoding check (set once it has run).
    pub decoder: std::sync::OnceLock<crate::codec_check::DecoderCapability>,
    /// Live device and camera status changes, pushed to the window as
    /// `vms://status` so dashboards update the moment something goes
    /// offline or comes back.
    pub status_updates: tokio::sync::broadcast::Sender<StatusUpdate>,
    /// Live alarm subscriptions to Dahua and Hikvision recorders.
    pub device_events: crate::device_events::DeviceEvents,
    /// Latest results of the periodic "is every camera recording" check.
    pub recording_health: crate::recording_health::RecordingHealth,
    /// Pending PTZ safety stops for Dahua channels (see `api::ptz`).
    pub ptz_stops: crate::api::ptz::SafetyStops,
}

const ONVIF_CLIENT_TTL: Duration = Duration::from_secs(300);
const ONVIF_TIMEOUT: Duration = Duration::from_secs(8);

/// Resolves a recorder playback key: the vendor playback address for the
/// remaining part of the requested range.
pub async fn resolve_playback(
    db: &Db,
    playbacks: &crate::stream::types::PlaybackRegistry,
    key: StreamKey,
) -> AppResult<StreamSource> {
    let entry = playbacks.get(key.playback).ok_or_else(|| AppError::invalid("this playback has been closed"))?;
    let channel = repo::get_channel(db, key.channel_id).await?;
    let device = repo::get_device(db, channel.device_id).await?;
    let start = entry.device_start + chrono::Duration::from_std(entry.played).unwrap_or_default();
    if start >= entry.device_end {
        return Err(AppError::invalid("the end of the requested range was reached"));
    }
    let url = crate::devices::templates::playback_url(
        &device.driver,
        &device.host,
        device.rtsp_port as u16,
        channel.channel_number,
        key.profile == StreamProfile::Sub,
        start,
        entry.device_end,
    )
    .ok_or_else(|| AppError::Unsupported("playback from the recorder needs a Dahua or Hikvision device".into()))?;
    let creds = repo::credentials(db, device.id).await?;
    let basic_auth = crate::devices::drivers::http::offers_only_basic(&creds);
    // The same range over the private protocol, when RTSP refuses it.
    let dvrip_playback = (device.driver == "dahua" && channel.channel_number > 0).then(|| {
        crate::stream::dvrip::PlaybackSource {
            target: DvripTarget {
                host: device.host.clone(),
                port: crate::stream::dvrip::DEFAULT_PORT,
                channel: channel.channel_number as u32,
                sub: key.profile == StreamProfile::Sub,
            },
            from: start,
            to: entry.device_end,
            device: creds.clone(),
            // Real time at the asked speed; a clip export as fast as it comes.
            speed: (!entry.download).then_some(entry.scale),
        }
    });
    Ok(StreamSource {
        url,
        basic_auth,
        username: creds.username,
        password: creds.password,
        transport: if creds.rtsp_transport == "udp" { RtspTransport::Udp } else { RtspTransport::Tcp },
        // Only sent when not normal speed: some recorders reject Scale.
        scale: (entry.scale != 1.0).then_some(entry.scale),
        no_rate_control: entry.download && device.driver == "dahua",
        dvrip: None,
        dvrip_playback,
    })
}

/// Resolves a stream key to a connectable source using the inventory and
/// the protected credential store.
pub async fn resolve_stream(db: &Db, key: StreamKey) -> AppResult<StreamSource> {
    let channel = repo::get_channel(db, key.channel_id).await?;
    if !channel.enabled {
        return Err(AppError::invalid("channel is disabled"));
    }
    // Live only: recordings made while a camera was there can still be played.
    if channel.no_camera && key.playback == 0 {
        return Err(AppError::invalid(crate::api::live::NO_CAMERA));
    }
    let device = repo::get_device(db, channel.device_id).await?;
    if !device.enabled {
        return Err(AppError::invalid("device is disabled"));
    }
    // Sub stream asked for but none configured: the main stream is shown.
    let sub = key.profile == StreamProfile::Sub && !channel.sub_stream_url.is_empty();
    let url = match key.profile {
        StreamProfile::Main => channel.main_stream_url,
        // A channel without a sub stream is shown from its main stream.
        StreamProfile::Sub if channel.sub_stream_url.is_empty() => channel.main_stream_url,
        StreamProfile::Sub => channel.sub_stream_url,
    };
    if url.is_empty() {
        return Err(AppError::invalid("no stream address is configured for this channel"));
    }
    // The device's password goes only to the device's own host, whatever a
    // channel's stream address says (edited, imported or restored).
    if !crate::devices::model::url_host_is(&url, &device.host) {
        return Err(AppError::invalid(format!(
            "the stream address of this camera points to a different host than its recorder ({}); \
             the recorder's password is not sent there. Correct the camera's stream address.",
            device.host
        )));
    }
    let creds = repo::credentials(db, device.id).await?;
    let basic_auth = crate::devices::drivers::http::offers_only_basic(&creds);
    Ok(StreamSource {
        url,
        basic_auth,
        username: creds.username,
        password: creds.password,
        transport: if creds.rtsp_transport == "udp" { RtspTransport::Udp } else { RtspTransport::Tcp },
        scale: None,
        no_rate_control: false,
        // Same host and credentials as RTSP; used only when RTSP refuses the
        // channel (see `stream::session`).
        dvrip: (device.driver == "dahua" && channel.channel_number > 0).then(|| DvripTarget {
            host: device.host.clone(),
            port: crate::stream::dvrip::DEFAULT_PORT,
            channel: channel.channel_number as u32,
            sub,
        }),
        dvrip_playback: None,
    })
}

impl Core {
    /// Opens the database and starts the engine. Must be called inside a
    /// Tokio runtime.
    pub async fn start(paths: AppPaths) -> AppResult<Arc<Core>> {
        paths.ensure()?;
        // Applies a staged restore (verified again; rolled back if the
        // restored file will not open), then opens and migrates.
        let (db, restore) = crate::backup::open_with_restore(&paths).await?;
        match repo::rescope_credentials(&db).await {
            Ok(r) if r.upgraded > 0 || r.pending > 0 => tracing::info!(
                upgraded = r.upgraded,
                pending = r.pending,
                "device passwords re-encrypted for all accounts on this computer; \
                 pending ones need the Windows account that saved them, or re-entry"
            ),
            Ok(_) => {}
            Err(e) => tracing::error!(error = %e, "re-encrypting device passwords failed"),
        }
        let core = Self::start_with_db(db, paths).await?;
        // Audit and event for a restore, in the database now in use.
        crate::backup::report_restore(&core, restore).await;
        Ok(core)
    }

    pub async fn start_with_db(db: Db, paths: AppPaths) -> AppResult<Arc<Core>> {
        users::ensure_builtin_roles(&db).await?;

        let playbacks: Arc<crate::stream::types::PlaybackRegistry> = Arc::default();
        let resolver: Resolver = {
            let (db, playbacks) = (db.clone(), playbacks.clone());
            Arc::new(move |key: StreamKey| {
                let (db, playbacks) = (db.clone(), playbacks.clone());
                Box::pin(async move {
                    if key.is_playback() {
                        resolve_playback(&db, &playbacks, key).await
                    } else {
                        resolve_stream(&db, key).await
                    }
                })
            })
        };
        let config = EngineConfig {
            max_viewers: settings::get_i64(&db, settings::MAX_VIEWERS).await? as usize,
            max_connecting: settings::get_i64(&db, settings::MAX_CONNECTING).await? as usize,
            dvrip_memory: Some(paths.data_dir.join("dvrip-channels.json")),
            ..EngineConfig::default()
        };
        let streams = StreamManager::with_playbacks(config, resolver, playbacks);
        streams.spawn_reaper();
        let media_port = crate::stream::server::start(streams.clone()).await?;

        let sessions = SessionManager::default();
        let idle = settings::get_i64(&db, settings::IDLE_LOCK_MINUTES).await?;
        sessions.set_idle_lock(Duration::from_secs(idle as u64 * 60));

        let events = Arc::new(EventEngine::new(db.clone()));
        // In the background: start-up does not wait for it.
        {
            let events = events.clone();
            tokio::spawn(async move {
                if let Err(e) = events.close_past_periods().await {
                    tracing::warn!(error = %e, "could not close past event periods");
                }
            });
        }
        let segment_secs = settings::get_i64(&db, settings::SEGMENT_SECONDS).await? as u64;
        let recorder = RecordingManager::new(db.clone(), streams.clone(), events.clone(), segment_secs);
        let recovered = recorder.recover().await?;
        if recovered > 0 {
            tracing::warn!(recovered, "recordings left open by an unclean shutdown were closed");
        }
        let core = Arc::new_cyclic(|this| Core {
            this: this.clone(),
            import_lock: tokio::sync::Mutex::new(()),
            camera_state_skipped: Default::default(),
            exports: Default::default(),
            decoder: std::sync::OnceLock::new(),
            status_updates: tokio::sync::broadcast::channel(512).0,
            device_events: Default::default(),
            recording_health: Default::default(),
            ptz_stops: Default::default(),
            audit: Audit::new(db.clone()),
            events,
            recorder,
            db,
            paths,
            sessions,
            streams,
            media_port,
            started: Instant::now(),
            onvif_clients: Mutex::new(HashMap::new()),
        });

        // Viewers end when their session ends, locks or is revoked.
        {
            let weak = Arc::downgrade(&core);
            core.streams.set_viewer_validator(Arc::new(move |token: &str| {
                weak.upgrade().is_some_and(|c| c.sessions.may_stream(token))
            }));
        }

        // Channels start as "unknown" after a restart: their last known
        // state says nothing about now.
        sqlx::query("UPDATE channels SET status = 'unknown'").execute(&core.db).await?;

        // ARC-07: each loop is restarted if it panics, so one bad device
        // reply cannot silently end health checks, schedules or retention.
        {
            let c = core.clone();
            spawn_supervised("stream events", move || stream_event_task(c.clone()));
        }
        let weak = Arc::downgrade(&core);
        let w = weak.clone();
        spawn_supervised("device supervisor", move || crate::supervisor::run(w.clone()));
        let w = weak.clone();
        spawn_supervised("daily time sync", move || crate::api::timesync::daily_task(w.clone()));
        let w = weak.clone();
        spawn_supervised("retention", move || retention_task(w.clone()));
        let w = weak.clone();
        spawn_supervised("daily backup", move || crate::backup::daily_task(w.clone()));
        let w = weak.clone();
        spawn_supervised("recording schedules", move || recording_task(w.clone()));
        let w = weak.clone();
        spawn_supervised("device events", move || crate::device_events::run(w.clone()));
        let w = weak.clone();
        spawn_supervised("recording health", move || crate::recording_health::run(w.clone()));
        let w = weak.clone();
        tokio::spawn(async move {
            let Some(core) = w.upgrade() else { return };
            let dir = crate::api::files::clip_dir(&core).await;
            drop(core);
            crate::api::device_export::remove_leftover_parts(dir).await;
        });
        Ok(core)
    }

    /// Returns a connected ONVIF client for a device, connecting if needed.
    pub async fn onvif(&self, device_id: i64) -> AppResult<Arc<OnvifClient>> {
        {
            let mut cache = self.onvif_clients.lock().unwrap_or_else(|e| e.into_inner());
            cache.retain(|_, (created, _)| created.elapsed() < ONVIF_CLIENT_TTL);
            if let Some((_, client)) = cache.get(&device_id) {
                return Ok(client.clone());
            }
        }
        let creds = repo::credentials(&self.db, device_id).await?;
        let client = Arc::new(OnvifClient::connect(creds, ONVIF_TIMEOUT).await?);
        self.onvif_clients
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(device_id, (Instant::now(), client.clone()));
        Ok(client)
    }

    /// Stops the engine in an orderly way before the process exits: closes
    /// every open recording so its file and row are finalised, stops all
    /// stream pulls, merges the write-ahead log into the database file and
    /// closes the pool. Safe to call more than once.
    pub async fn shutdown(&self) {
        let recordings = self.recorder.list_active().len();
        tracing::info!(recordings, streams = self.streams.session_count(), "Sentravue shutting down");
        // First, so no PTZ camera is left turning once the safety timers are gone.
        self.ptz_stops.flush().await;
        self.recorder.shut_down().await;
        self.streams.stop_all();
        self.device_events.stop_all();
        if !self.db.is_closed() {
            match sqlx::query_as::<_, (i64, i64, i64)>("PRAGMA wal_checkpoint(TRUNCATE)").fetch_one(&self.db).await {
                Ok((0, log, done)) => tracing::info!(log_pages = log, checkpointed = done, "database checkpointed"),
                Ok((busy, _, _)) => tracing::warn!(busy, "database checkpoint could not complete"),
                Err(e) => tracing::error!(error = %e, "database checkpoint failed"),
            }
            self.db.close().await;
        }
        tracing::info!("Sentravue stopped cleanly");
    }

    /// A shared handle to this core, for background tasks started by a
    /// command. The core lives as long as the application, so this holds.
    pub fn self_arc(&self) -> Arc<Core> {
        self.this.upgrade().expect("core is alive while its methods run")
    }

    /// Runs the H.265 decoding check once and records the result: a log
    /// line always, and a warning event when video will not play here.
    pub async fn check_decoder(&self) {
        let cap = tokio::task::spawn_blocking(crate::codec_check::check).await.unwrap_or_default();
        tracing::info!(
            checked = cap.checked,
            hevc_hardware = cap.hevc_hardware,
            hevc_windows_decoder = ?cap.hevc_windows_decoder,
            adapters = ?cap.adapters.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
            "H.265 decoding check"
        );
        if cap.h265_blocked() {
            self.events
                .record_logged(NewEvent {
                    kind: kind::DECODER_SUPPORT,
                    severity: "critical",
                    source: "system",
                    device_id: None,
                    channel_id: None,
                    message: cap.summary.clone(),
                    details: serde_json::json!({ "adapters": cap.adapters }),
                })
                .await;
        }
        let _ = self.decoder.set(cap);
    }

    /// Drops the cached client after a device's settings changed.
    pub fn forget_onvif(&self, device_id: i64) {
        self.onvif_clients.lock().unwrap_or_else(|e| e.into_inner()).remove(&device_id);
    }
}

/// Turns stream state changes into channel status and events. Only
/// transitions are recorded, so a flapping camera does not flood the log
/// with identical entries.
async fn stream_event_task(core: Arc<Core>) {
    let mut rx = core.streams.events();
    loop {
        let EngineEvent { key, state } = match rx.recv().await {
            Ok(ev) => ev,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                tracing::warn!(missed = n, "stream event backlog overflowed");
                continue;
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
        };
        // A playback's state says nothing about the camera's live health
        // (a playback ends, or a past range has no video).
        if key.is_playback() {
            continue;
        }
        let (status, event): (&str, Option<(&'static str, &'static str, String)>) = match &state {
            SessionState::Live => ("online", Some((kind::VIDEO_RESTORED, "info", "Video restored".into()))),
            SessionState::Reconnecting(reason) => {
                ("offline", Some((kind::VIDEO_LOSS, "warning", format!("Video lost: {reason}"))))
            }
            SessionState::AuthFailed => (
                "auth_failed",
                Some((kind::DEVICE_AUTH_FAILED, "critical", "The device rejected the stored credentials".into())),
            ),
            SessionState::Error(reason) => {
                ("error", Some((kind::STREAM_ERROR, "warning", format!("Stream unavailable: {reason}"))))
            }
            SessionState::Idle | SessionState::Connecting | SessionState::Stopped => continue,
        };
        let previous = match repo::set_channel_status(&core.db, key.channel_id, status).await {
            Ok(p) => p,
            Err(e) => {
                tracing::error!(error = %e, "failed to update channel status");
                continue;
            }
        };
        // `previous` is Some only when the status actually changed.
        let Some(previous) = previous else { continue };
        if let Ok(ch) = repo::get_channel(&core.db, key.channel_id).await {
            let detail = match &state {
                SessionState::Reconnecting(r) | SessionState::Error(r) => r.clone(),
                SessionState::AuthFailed => "the camera rejected the credentials".into(),
                _ => String::new(),
            };
            core.publish_status("channel", key.channel_id, ch.device_id, status, &detail);
        }
        tracing::info!(
            channel_id = key.channel_id,
            profile = key.profile.as_str(),
            from = %previous,
            to = status,
            state = ?state,
            "channel status changed"
        );
        let Some((kind, severity, message)) = event else { continue };
        let device_id = repo::get_channel(&core.db, key.channel_id).await.ok().map(|c| c.device_id);
        if kind == kind::VIDEO_RESTORED && previous == "unknown" {
            // The first connection after start is not reported as a recovery,
            // but it does end a video loss still open from before the restart.
            let now = crate::db::now();
            if let Err(e) = core
                .events
                .close_open(device_id, Some(key.channel_id), &[kind::VIDEO_LOSS, kind::STREAM_ERROR], &now)
                .await
            {
                tracing::warn!(error = %e, "could not close an earlier video loss");
            }
            continue;
        }
        core.events
            .record_logged(NewEvent {
                kind,
                severity,
                source: "system",
                device_id,
                channel_id: Some(key.channel_id),
                message,
                details: serde_json::json!({ "profile": key.profile.as_str() }),
            })
            .await;
    }
}

const HEALTH_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

/// Checks whether a device accepts TCP connections on its service port.
pub async fn probe_reachable(host: &str, port: u16) -> bool {
    let target = format!("{}:{port}", crate::devices::model::url_host(host));
    matches!(tokio::time::timeout(HEALTH_CONNECT_TIMEOUT, tokio::net::TcpStream::connect(target)).await, Ok(Ok(_)))
}

/// Checks every enabled device once, regardless of schedule (see
/// [`crate::supervisor`], which runs these checks continuously).
pub async fn health_pass(core: &Arc<Core>) -> AppResult<()> {
    crate::supervisor::pass(core, &mut Default::default()).await.map(|_| ())
}

/// Keeps recorders in step with the schedules and applies storage rules.
async fn recording_task(core: std::sync::Weak<Core>) {
    let mut tick: u64 = 0;
    loop {
        tokio::time::sleep(Duration::from_secs(if tick == 0 { 5 } else { 20 })).await;
        let Some(core) = core.upgrade() else { return };
        if let Err(e) = core.recorder.apply_schedules(chrono::Local::now()).await {
            tracing::error!(error = %e, "applying recording schedules failed");
        }
        // Storage rules every five minutes (and on the first pass).
        if tick.is_multiple_of(15) {
            match core.recorder.storage_pass().await {
                Ok(n) if n > 0 => tracing::info!(removed = n, "storage retention removed recordings"),
                Ok(_) => {}
                Err(e) => tracing::error!(error = %e, "storage pass failed"),
            }
        }
        tick += 1;
    }
}

/// Applies event and audit retention once a day.
async fn retention_task(core: std::sync::Weak<Core>) {
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        let Some(core) = core.upgrade() else { return };
        if let Ok(days) = settings::get_i64(&core.db, settings::EVENT_RETENTION_DAYS).await {
            match core.events.purge_older_than_days(days).await {
                Ok(n) if n > 0 => tracing::info!(removed = n, "event retention applied"),
                Ok(_) => {}
                Err(e) => tracing::error!(error = %e, "event retention failed"),
            }
        }
        if let Ok(days) = settings::get_i64(&core.db, settings::AUDIT_RETENTION_DAYS).await {
            let cutoff = (chrono::Utc::now() - chrono::Duration::days(days))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
            let actor = crate::security::audit::Actor::system();
            if let Err(e) = core.audit.purge_older_than(&actor, &cutoff).await {
                tracing::error!(error = %e, "audit retention failed");
            }
        }
        drop(core);
        tokio::time::sleep(Duration::from_secs(24 * 60 * 60)).await;
    }
}

/// Initialises logging to a daily-rotated file. The returned guard must be
/// kept alive for the lifetime of the process.
pub fn init_logging(log_dir: &Path) -> Option<tracing_appender::non_blocking::WorkerGuard> {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    use tracing_subscriber::EnvFilter;

    std::fs::create_dir_all(log_dir).ok()?;
    let appender = tracing_appender::rolling::Builder::new()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix("sentravue")
        .filename_suffix("log")
        .max_log_files(14)
        .build(log_dir)
        .ok()?;
    let (writer, guard) = tracing_appender::non_blocking(appender);
    let filter = EnvFilter::try_from_env("SENTRAVUE_LOG").unwrap_or_else(|_| EnvFilter::new("info,sentravue_lib=info"));
    let file_layer = tracing_subscriber::fmt::layer().with_writer(writer).with_ansi(false).with_target(true);
    let registry = tracing_subscriber::registry().with(filter).with(file_layer);
    #[cfg(debug_assertions)]
    let registry = registry.with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr));
    registry.try_init().ok()?;
    Some(guard)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use crate::devices::model::{ChannelInput, DeviceInput};

    async fn core() -> (Arc<Core>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let db = db::open_in_memory().await.unwrap();
        let core = Core::start_with_db(db, AppPaths::new(dir.path())).await.unwrap();
        (core, dir)
    }

    fn device(host: &str, port: i64) -> DeviceInput {
        DeviceInput {
            name: "Test NVR".into(),
            kind: "nvr".into(),
            driver: "rtsp".into(),
            host: host.into(),
            http_port: 80,
            rtsp_port: port,
            use_https: false,
            username: "viewer".into(),
            password: Some("stream-pass-1".into()),
            rtsp_transport: "tcp".into(),
            group_id: None,
            enabled: true,
            notes: String::new(),
            manufacturer: String::new(),
            model: String::new(),
        }
    }

    #[tokio::test]
    async fn resolver_uses_stored_credentials_and_profile_fallback() {
        let (core, _dir) = core().await;
        let d = repo::create_device(&core.db, device("192.0.2.20", 554)).await.unwrap();
        let ch = repo::create_channel(
            &core.db,
            d.id,
            ChannelInput {
                channel_number: 1,
                name: "Gate".into(),
                enabled: true,
                main_stream_url: "rtsp://192.0.2.20:554/main".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let main = resolve_stream(&core.db, StreamKey { channel_id: ch.id, profile: StreamProfile::Main, playback: 0 })
            .await
            .unwrap();
        assert_eq!(main.url, "rtsp://192.0.2.20:554/main");
        assert_eq!((main.username.as_str(), main.password.as_str()), ("viewer", "stream-pass-1"));
        let sub = resolve_stream(&core.db, StreamKey { channel_id: ch.id, profile: StreamProfile::Sub, playback: 0 })
            .await
            .unwrap();
        assert_eq!(sub.url, main.url, "falls back to the main stream");
    }

    #[tokio::test]
    async fn resolver_refuses_disabled_or_unconfigured_channels() {
        let (core, _dir) = core().await;
        let d = repo::create_device(&core.db, device("192.0.2.20", 554)).await.unwrap();
        let empty = repo::create_channel(
            &core.db,
            d.id,
            ChannelInput { channel_number: 1, name: "No URL".into(), enabled: true, ..Default::default() },
        )
        .await
        .unwrap();
        let key = |id| StreamKey { channel_id: id, profile: StreamProfile::Main, playback: 0 };
        assert!(resolve_stream(&core.db, key(empty.id)).await.is_err());
        assert!(resolve_stream(&core.db, key(9999)).await.is_err());
        repo::set_devices_enabled(&core.db, &[d.id], false).await.unwrap();
        assert!(resolve_stream(&core.db, key(empty.id)).await.is_err());
    }

    #[tokio::test]
    async fn health_pass_detects_offline_and_recovery_with_events() {
        let (core, _dir) = core().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port() as i64;
        let d = repo::create_device(&core.db, device("127.0.0.1", port)).await.unwrap();

        health_pass(&core).await.unwrap();
        assert_eq!(repo::get_device(&core.db, d.id).await.unwrap().status, "online");
        let list = |core: Arc<Core>| async move { core.events.list(&Default::default(), None).await.unwrap() };
        assert!(list(core.clone()).await.is_empty(), "first contact is not an event");

        drop(listener);
        health_pass(&core).await.unwrap();
        assert_eq!(repo::get_device(&core.db, d.id).await.unwrap().status, "offline");
        let events = list(core.clone()).await;
        assert_eq!(events.len(), 1);
        assert_eq!((events[0].kind.as_str(), events[0].severity.as_str()), (kind::DEVICE_OFFLINE, "critical"));

        // A second pass in the same state adds nothing.
        health_pass(&core).await.unwrap();
        assert_eq!(list(core.clone()).await.len(), 1);

        let _listener = tokio::net::TcpListener::bind(("127.0.0.1", port as u16)).await.unwrap();
        health_pass(&core).await.unwrap();
        let events = list(core.clone()).await;
        assert_eq!(events[0].kind, kind::DEVICE_ONLINE);
    }

    /// BE-06 / OPS-10: recordings in a disabled storage location still expire;
    /// recent ones there are kept, and enabled locations behave as before.
    #[tokio::test]
    async fn retention_also_expires_recordings_in_disabled_locations() {
        let (core, dir) = core().await;
        let store = dir.path().join("old-drive");
        std::fs::create_dir_all(&store).unwrap();
        let t = db::now();
        let loc = sqlx::query(
            "INSERT INTO storage_locations (name, path, enabled, min_free_gb, retention_days, created_at) \
             VALUES ('Old drive', ?, 0, 0, 7, ?)",
        )
        .bind(store.to_string_lossy().as_ref())
        .bind(&t)
        .execute(&core.db)
        .await
        .unwrap()
        .last_insert_rowid();
        let file = |name: &str| {
            let p = store.join(name);
            std::fs::write(&p, b"mp4").unwrap();
            p.to_string_lossy().to_string()
        };
        let old = (chrono::Utc::now() - chrono::Duration::days(30)).to_rfc3339();
        let recent = (chrono::Utc::now() - chrono::Duration::days(1)).to_rfc3339();
        for (path, started) in [(file("old.mp4"), &old), (file("recent.mp4"), &recent)] {
            sqlx::query(
                "INSERT INTO recordings (location_id, file_path, started_at, ended_at, trigger, status) \
                 VALUES (?, ?, ?, ?, 'continuous', 'complete')",
            )
            .bind(loc)
            .bind(&path)
            .bind(started)
            .bind(started)
            .execute(&core.db)
            .await
            .unwrap();
        }
        core.recorder.storage_pass().await.unwrap();
        assert!(!store.join("old.mp4").exists(), "the 30-day-old recording expired (7-day retention)");
        assert!(store.join("recent.mp4").exists(), "the recent recording is kept");
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM recordings").fetch_one(&core.db).await.unwrap();
        assert_eq!(left, 1);
        let events = core.events.list(&Default::default(), None).await.unwrap();
        assert!(events.iter().all(|e| !e.kind.starts_with("storage_")), "no free-space alarm for a disabled location");
    }

    /// ARC-07: a panicking loop is restarted; a loop that ends normally is not.
    #[tokio::test]
    async fn supervised_tasks_restart_after_a_panic() {
        let runs = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let r = runs.clone();
        spawn_supervised("test", move || {
            let r = r.clone();
            async move {
                // Panics on the first two runs, then ends normally.
                if r.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 2 {
                    panic!("simulated task failure");
                }
            }
        });
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 3, "restarted twice, then stopped");
    }

    /// ARC-01 / OPS-01 / SEC-01: one engine per data folder, whatever the
    /// Windows session. A second lock on the same folder (another handle,
    /// as another process or session would hold) is refused until the
    /// first is released.
    #[test]
    fn data_folder_lock_admits_one_engine_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let first = lock_data_dir(dir.path()).unwrap();
        let second = lock_data_dir_waiting(dir.path(), Duration::from_millis(600));
        assert!(matches!(second, Err(AppError::Conflict(_))), "a second engine is refused");
        drop(first);
        let again = lock_data_dir(dir.path());
        assert!(again.is_ok(), "the lock is released with its holder (and by the OS on a crash)");
        drop(again);

        // A restarting copy waits for the old one to let go (the restart
        // race found by the red-team review).
        let holder = lock_data_dir(dir.path()).unwrap();
        let path = dir.path().to_path_buf();
        let waiter = std::thread::spawn(move || lock_data_dir_waiting(&path, Duration::from_secs(5)));
        std::thread::sleep(Duration::from_millis(700));
        drop(holder);
        assert!(waiter.join().unwrap().is_ok(), "the new copy gets the lock once the old one exits");

        // The lock file cannot be deleted while held (Windows).
        #[cfg(windows)]
        {
            let _held = lock_data_dir(dir.path()).unwrap();
            assert!(std::fs::remove_file(dir.path().join("sentravue.lock")).is_err());
        }
    }

    #[cfg(windows)]
    #[test]
    fn shared_dir_permissions_are_explicit_and_not_inherited() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("Sentravue");
        std::fs::create_dir(&dir).unwrap();
        secure_shared_dir(&dir).unwrap();
        let out = std::process::Command::new("icacls").arg(&dir).output().unwrap();
        let acl = String::from_utf8_lossy(&out.stdout);
        assert!(!acl.contains("(I)"), "no inherited entries remain:\n{acl}");
        // SYSTEM, Administrators and this account, plus the operators group
        // when it exists on this computer; never Authenticated Users or Users.
        let group = acl.contains(OPERATORS_GROUP) as usize;
        assert_eq!(acl.matches("(OI)(CI)").count(), 3 + group, "{acl}");
        assert!(!acl.contains("Authenticated Users") && !acl.contains("BUILTIN\\Users"), "{acl}");
        let user = std::env::var("USERNAME").unwrap();
        assert!(acl.to_lowercase().contains(&user.to_lowercase()), "the creating account has access:\n{acl}");
        // A subfolder created afterwards inherits exactly those entries.
        let sub = dir.join("logs");
        std::fs::create_dir(&sub).unwrap();
        let out = std::process::Command::new("icacls").arg(&sub).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).matches("(I)").count(), 3 + group);
    }

    #[tokio::test]
    async fn legacy_per_user_data_is_migrated_once() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("legacy");
        // A 0.1 database left with uncheckpointed writes in its WAL.
        let old = db::open(&legacy.join(crate::legacy::DB_FILE)).await.unwrap();
        repo::create_device(&old, device("192.0.2.40", 554)).await.unwrap();
        std::fs::write(legacy.join("autologin.bin"), b"secret-blob").unwrap();
        std::fs::create_dir_all(legacy.join("backups")).unwrap();
        std::fs::write(legacy.join("backups").join("b1.db"), b"backup").unwrap();
        std::fs::write(legacy.join("backups").join("notes.txt"), b"skip").unwrap();

        let paths = AppPaths::with_user_dir(&root.path().join("shared"), &root.path().join("user"));
        assert!(migrate_legacy_data(&legacy, &paths).await.unwrap());
        old.close().await;

        let new = db::open(&paths.db_file).await.unwrap();
        assert_eq!(repo::list_devices(&new).await.unwrap().len(), 1, "data in the old WAL is included");
        assert_eq!(std::fs::read(paths.user_dir.join("autologin.bin")).unwrap(), b"secret-blob");
        assert!(paths.backup_dir.join("b1.db").is_file());
        assert!(!paths.backup_dir.join("notes.txt").exists());
        assert!(legacy.join(MIGRATED_NOTE).is_file());
        assert!(legacy.join(crate::legacy::DB_FILE).is_file(), "the old database is left in place");
        assert!(!paths.db_file.with_extension("db.migrating").exists());

        // Never overwrites a shared database that already exists.
        assert!(!migrate_legacy_data(&legacy, &paths).await.unwrap());
        // Nothing to do without an old database.
        let other = AppPaths::new(&root.path().join("fresh"));
        assert!(!migrate_legacy_data(&root.path().join("missing"), &other).await.unwrap());
    }

    #[tokio::test]
    async fn shutdown_checkpoints_and_removes_the_write_ahead_log() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(dir.path());
        let core = Core::start(paths.clone()).await.unwrap();
        repo::create_device(&core.db, device("192.0.2.30", 554)).await.unwrap();
        let wal = paths.db_file.with_extension("db-wal");
        assert!(wal.exists(), "WAL mode writes go to the log first");

        core.shutdown().await;
        assert!(core.db.is_closed());
        // BE-12: nothing (e.g. the scheduler) can start a recording any more.
        let start = core.recorder.start(1, StreamProfile::Main, crate::recording::Trigger::Manual).await;
        assert!(start.is_err(), "no recording starts after shutdown");
        let wal_len = std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
        assert_eq!(wal_len, 0, "the log is merged and truncated on shutdown");
        core.shutdown().await; // second call is harmless

        // The data survives in the main file alone.
        let reopened = db::open(&paths.db_file).await.unwrap();
        assert_eq!(repo::list_devices(&reopened).await.unwrap().len(), 1);
    }
}
