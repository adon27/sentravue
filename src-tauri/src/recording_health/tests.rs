use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;
use crate::api::testkit;
use crate::devices::model::{ChannelInput, DeviceInput};
use crate::security::permissions as p;

fn t(s: &str) -> NaiveDateTime {
    NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").unwrap()
}

fn span(start: &str, end: &str) -> RecordSpan {
    RecordSpan { start: t(start), end: t(end), kind: "timing".into() }
}

const MIN15: chrono::Duration = chrono::Duration::minutes(15);

// ---- "not recording" decision --------------------------------------------------

#[test]
fn recording_within_the_window_is_ok() {
    let now = t("2026-11-16 10:40:00");
    // Open file whose end is the current minute.
    let v = assess(&[span("2026-11-16 10:00:00", "2026-11-16 10:39:30")], now, MIN15);
    assert_eq!(v.recording, Recording::Ok);
    // A file that ended 14 minutes ago is still inside the window.
    let v = assess(&[span("2026-11-16 10:00:00", "2026-11-16 10:26:00")], now, MIN15);
    assert_eq!(v.recording, Recording::Ok);
}

#[test]
fn a_gap_longer_than_the_window_is_missing() {
    let now = t("2026-11-16 10:40:00");
    let v = assess(
        &[span("2026-11-16 09:00:00", "2026-11-16 10:00:00"), span("2026-11-16 10:00:00", "2026-11-16 10:20:00")],
        now,
        MIN15,
    );
    assert_eq!(v.recording, Recording::Missing);
    assert_eq!(v.last_end, Some(t("2026-11-16 10:20:00")));
    assert!(v.reason.contains("15 minutes"), "{}", v.reason);
    assert_eq!(assess(&[], now, MIN15).recording, Recording::Missing);
}

#[test]
fn hourly_file_not_listed_yet_gets_grace() {
    let now = t("2026-11-16 10:40:00");
    // Last listed file closed on the hour (within the grace either side).
    for end in ["2026-11-16 10:00:00", "2026-11-16 10:01:30", "2026-11-16 09:58:30"] {
        let v = assess(&[span("2026-11-16 09:00:00", end)], now, MIN15);
        assert_eq!(v.recording, Recording::Ok, "end {end}");
        assert!(v.reason.contains("not listed yet"));
    }
    // Ended well before the hour: not recording.
    let v = assess(&[span("2026-11-16 09:00:00", "2026-11-16 09:50:00")], now, MIN15);
    assert_eq!(v.recording, Recording::Missing);
}

#[test]
fn spans_starting_after_now_are_ignored() {
    // A recorder whose stored skew is stale could list "future" footage;
    // it says nothing about the present.
    let now = t("2026-11-16 10:40:00");
    let v = assess(&[span("2026-11-16 11:30:00", "2026-11-16 11:45:00")], now, MIN15);
    assert_eq!(v.recording, Recording::Missing);
}

#[test]
fn search_range_reaches_back_to_the_last_hour_boundary() {
    let (from, to) = search_range(t("2026-11-16 10:40:00"), MIN15);
    assert_eq!(from, t("2026-11-16 09:56:00"));
    assert_eq!(to, t("2026-11-16 10:42:00"));
    let (from, _) = search_range(t("2026-11-16 10:05:00"), MIN15);
    assert_eq!(from, t("2026-11-16 09:50:00"), "the window itself when it reaches further");
}

// ---- disk judgement ------------------------------------------------------------

fn disk(state: DiskState, total_gb: Option<u64>, free_gb: Option<u64>) -> DiskInfo {
    let gb = |v: u64| v * 1_000_000_000;
    DiskInfo {
        name: "hdd1".into(),
        state,
        raw_state: format!("{state:?}"),
        total_bytes: total_gb.map(gb),
        free_bytes: free_gb.map(gb),
    }
}

fn storage(disks: Vec<DiskInfo>, overwrite: Option<bool>) -> StorageStatus {
    StorageStatus { disks, overwrite, recognised: true }
}

#[test]
fn disk_judgement() {
    let ok = storage(vec![disk(DiskState::Ok, Some(1000), Some(400))], None);
    let r = judge_disks(&ok, 5, 4, 0);
    assert_eq!((r.status, r.free_percent), (DiskStatus::Ok, Some(40.0)));

    let failed = storage(vec![disk(DiskState::Ok, Some(1000), Some(400)), disk(DiskState::Error, None, None)], None);
    assert_eq!(judge_disks(&failed, 5, 4, 0).status, DiskStatus::Error);
    let raw = storage(vec![disk(DiskState::Unformatted, Some(1000), None)], None);
    assert_eq!(judge_disks(&raw, 5, 0, 4).status, DiskStatus::Unformatted);

    assert_eq!(judge_disks(&storage(vec![], None), 5, 0, 4).status, DiskStatus::NoDisk);
    // "No disk" while footage is being written: a misread reply.
    assert_eq!(judge_disks(&storage(vec![], None), 5, 3, 0).status, DiskStatus::Unknown);
    let unrecognised = StorageStatus { recognised: false, ..Default::default() };
    assert_eq!(judge_disks(&unrecognised, 5, 0, 4).status, DiskStatus::Unknown);
}

#[test]
fn full_disk_is_fine_only_when_overwriting() {
    let full = |ow| storage(vec![disk(DiskState::Ok, Some(1000), Some(0))], ow);
    assert_eq!(judge_disks(&full(Some(true)), 5, 0, 4).status, DiskStatus::FullOverwriting);
    assert_eq!(judge_disks(&full(Some(false)), 5, 4, 0).status, DiskStatus::Full);
    // Not said by the device: inferred from every camera still recording.
    assert_eq!(judge_disks(&full(None), 5, 4, 0).status, DiskStatus::FullOverwriting);
    assert_eq!(judge_disks(&full(None), 5, 3, 1).status, DiskStatus::Full);
    // 0 % turns the warning off.
    assert_eq!(judge_disks(&full(None), 0, 3, 1).status, DiskStatus::Ok);
    // Sizes unknown: no free-space judgement.
    let sizeless = storage(vec![disk(DiskState::Ok, None, None)], None);
    assert_eq!(judge_disks(&sizeless, 5, 0, 1).status, DiskStatus::Ok);
}

// ---- transitions ---------------------------------------------------------------

fn channel(id: i64, name: &str) -> Channel {
    Channel {
        id,
        device_id: 1,
        channel_number: id,
        name: name.into(),
        enabled: true,
        main_stream_url: String::new(),
        sub_stream_url: String::new(),
        onvif_main_token: String::new(),
        onvif_sub_token: String::new(),
        ptz_capable: false,
        ptz_manual: None,
        codec: String::new(),
        width: 0,
        height: 0,
        status: "unknown".into(),
        group_id: None,
        no_camera: false,
        created_at: String::new(),
        updated_at: String::new(),
    }
}

fn verdict(recording: Recording) -> ChannelVerdict {
    ChannelVerdict { recording, reason: "x".into(), last_end: None }
}

#[test]
fn channel_events_only_on_transitions() {
    let mut r = Reported::default();
    let gate = channel(7, "Gate");
    assert!(r.channel_transition("XVR", &gate, &verdict(Recording::Ok)).is_none(), "healthy start: silent");
    let e = r.channel_transition("XVR", &gate, &verdict(Recording::Missing)).unwrap();
    assert_eq!((e.kind, e.severity, e.channel_id), (kind::RECORDING_MISSING, "critical", Some(7)));
    assert!(e.message.contains("Gate on XVR is not recording"));
    assert!(r.channel_transition("XVR", &gate, &verdict(Recording::Missing)).is_none(), "no repeat");
    assert!(r.channel_transition("XVR", &gate, &verdict(Recording::Unknown)).is_none(), "unknown changes nothing");
    assert!(r.channel_transition("XVR", &gate, &verdict(Recording::Missing)).is_none());
    let e = r.channel_transition("XVR", &gate, &verdict(Recording::Ok)).unwrap();
    assert_eq!(e.kind, kind::RECORDING_RESTORED);
    assert!(r.channel_transition("XVR", &gate, &verdict(Recording::Ok)).is_none());
}

#[test]
fn disk_events_only_on_transitions() {
    let mut r = Reported::default();
    let rep = |status| DiskReport { status, ..DiskReport::unknown("d".into()) };
    assert!(r.disk_transition("XVR", &rep(DiskStatus::Ok)).is_none());
    assert!(r.disk_transition("XVR", &rep(DiskStatus::FullOverwriting)).is_none());
    assert_eq!(r.disk_transition("XVR", &rep(DiskStatus::Error)).unwrap().kind, kind::RECORDER_DISK_ERROR);
    assert!(r.disk_transition("XVR", &rep(DiskStatus::Error)).is_none());
    assert!(r.disk_transition("XVR", &rep(DiskStatus::Unknown)).is_none());
    // A different problem is a new event.
    assert_eq!(r.disk_transition("XVR", &rep(DiskStatus::NoDisk)).unwrap().kind, kind::RECORDER_NO_DISK);
    assert_eq!(r.disk_transition("XVR", &rep(DiskStatus::Ok)).unwrap().kind, kind::RECORDER_DISK_OK);
    assert!(r.disk_transition("XVR", &rep(DiskStatus::Ok)).is_none());
    let full = r.disk_transition("XVR", &rep(DiskStatus::Full)).unwrap();
    assert_eq!((full.kind, full.severity), (kind::RECORDER_DISK_FULL, "warning"));
}

// ---- end to end against a simulated Hikvision recorder -------------------------

type Handler = Arc<dyn Fn(&str, &str) -> (u16, String) + Send + Sync>;

/// A recorder that requires Digest and answers each request by
/// `handler(path, body)` (with `reject`, refuses the password on the
/// health-check paths). Only
/// requests under `/ISAPI/ContentMgmt/` (the health check's search and
/// disk requests) are counted: the core's other background loops (device
/// supervisor, alarm subscription) may also reach this recorder. The
/// shared `testserver` answers by path alone,
/// which cannot give two channels different search results (both are a
/// POST to the same path). Returns the port and the request count.
async fn recorder(handler: Handler, reject: bool) -> (u16, Arc<AtomicUsize>) {
    let count = Arc::new(AtomicUsize::new(0));
    let counter = count.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let (handler, counter) = (handler.clone(), counter.clone());
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16384];
                let mut len = 0;
                loop {
                    let Ok(n) = sock.read(&mut buf[len..]).await else { return };
                    if n == 0 {
                        return;
                    }
                    len += n;
                    let text = String::from_utf8_lossy(&buf[..len]).to_string();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let cl = text
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().to_string())
                            })
                            .and_then(|v| v.parse::<usize>().ok())
                            .unwrap_or(0);
                        if len >= end + 4 + cl {
                            break;
                        }
                    }
                }
                let text = String::from_utf8_lossy(&buf[..len]).to_string();
                let path = text.split_whitespace().nth(1).unwrap_or("/").to_string();
                if path.starts_with("/ISAPI/ContentMgmt/") {
                    counter.fetch_add(1, Ordering::SeqCst);
                }
                let body = text.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
                // `reject` refuses only the health check's requests, so the
                // supervisor running beside the test still sees the device
                // online and leaves its status alone.
                let refused = reject && path.starts_with("/ISAPI/ContentMgmt/");
                let authed =
                    !refused && text.lines().any(|l| l.to_ascii_lowercase().starts_with("authorization: digest"));
                let resp = if authed {
                    let (status, body) = handler(&path, body);
                    format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                } else {
                    "HTTP/1.1 401 X\r\nWWW-Authenticate: Digest realm=\"DVR\", qop=\"auth\", nonce=\"n1\"\r\n\
                     Content-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string()
                };
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    (port, count)
}

const SKEW: i64 = -3600; // the recorder's clock is an hour slow

fn hik_result(spans: &[(NaiveDateTime, NaiveDateTime)]) -> String {
    let f = |t: NaiveDateTime| t.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let items: String = spans
        .iter()
        .map(|(s, e)| {
            format!(
                "<searchMatchItem><trackID>101</trackID><timeSpan><startTime>{}</startTime><endTime>{}</endTime></timeSpan>\
                 <metadataMatches><metadataDescriptor>recordType.meta.hikvision.com/timing</metadataDescriptor></metadataMatches></searchMatchItem>",
                f(*s),
                f(*e)
            )
        })
        .collect();
    let status = if spans.is_empty() { "NO MATCHES" } else { "OK" };
    format!(
        r#"<CMSearchResult version="2.0" xmlns="http://www.hikvision.com/ver20/XMLSchema"><searchID>X</searchID><responseStatus>true</responseStatus><responseStatusStrg>{status}</responseStatusStrg><numOfMatches>{}</numOfMatches><matchList>{items}</matchList></CMSearchResult>"#,
        spans.len()
    )
}

const STORAGE_FAILED: &str = r#"<storage version="2.0" xmlns="http://www.hikvision.com/ver20/XMLSchema"><hddList>
<hdd><id>1</id><hddName>hdd1</hddName><status>ok</status><capacity>953869</capacity><freeSpace>0</freeSpace></hdd>
<hdd><id>2</id><hddName>hdd2</hddName><status>error</status><capacity>953869</capacity><freeSpace>0</freeSpace></hdd>
</hddList></storage>"#;

/// Channel 1 records continuously; channel 2 records only once
/// `second_records` is set. Spans are in the recorder's (slow) clock.
/// It also answers the clock request, so the core's own device supervisor
/// (running beside the test) sees it online with the same skew, unless
/// `answers_clock` is false (then the supervisor marks it "error").
fn hikvision_recorder(second_records: Arc<AtomicBool>, answers_clock: bool) -> Handler {
    Arc::new(move |path: &str, body: &str| {
        let now_dev = chrono::Local::now().naive_local() + chrono::Duration::seconds(SKEW);
        let recording = vec![(now_dev - chrono::Duration::minutes(50), now_dev - chrono::Duration::seconds(20))];
        match path {
            "/ISAPI/ContentMgmt/search" if body.contains("<trackID>101</trackID>") => (200, hik_result(&recording)),
            "/ISAPI/ContentMgmt/search" if body.contains("<trackID>201</trackID>") => {
                let spans = if second_records.load(Ordering::SeqCst) { recording } else { vec![] };
                (200, hik_result(&spans))
            }
            "/ISAPI/ContentMgmt/Storage" => (200, STORAGE_FAILED.to_string()),
            "/ISAPI/System/time" if answers_clock => {
                (200, format!("<Time><localTime>{}+05:30</localTime></Time>", now_dev.format("%Y-%m-%dT%H:%M:%S")))
            }
            _ => (404, "Not Found".into()),
        }
    })
}

fn hik_input(port: u16) -> DeviceInput {
    DeviceInput {
        name: "DVR .227".into(),
        kind: "dvr".into(),
        driver: "hikvision".into(),
        host: "127.0.0.1".into(),
        http_port: port as i64,
        rtsp_port: 554,
        use_https: false,
        username: "viewer".into(),
        password: Some("pw".into()),
        rtsp_transport: "tcp".into(),
        group_id: None,
        enabled: true,
        notes: String::new(),
        manufacturer: String::new(),
        model: String::new(),
    }
}

async fn add_channel(core: &Core, device_id: i64, n: i64, name: &str) -> Channel {
    repo::create_channel(
        &core.db,
        device_id,
        ChannelInput {
            channel_number: n,
            name: name.into(),
            enabled: true,
            main_stream_url: format!("rtsp://127.0.0.1:554/Streaming/Channels/{n}01"),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

fn kinds(events: &[crate::events::Event]) -> Vec<&str> {
    let mut k: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
    k.sort();
    k
}

async fn health_events(core: &Core) -> Vec<crate::events::Event> {
    let all = core.events.list(&Default::default(), None).await.unwrap();
    all.into_iter().filter(|e| e.kind.starts_with("recording_") || e.kind.starts_with("recorder_")).collect()
}

#[tokio::test]
async fn silent_channel_and_failed_disk_are_reported_once_and_cleared() {
    let f = testkit::fixture().await;
    let core = &f.core;
    let second = Arc::new(AtomicBool::new(false));
    let (port, _) = recorder(hikvision_recorder(second.clone(), true), false).await;
    let d = repo::create_device(&core.db, hik_input(port)).await.unwrap();
    let gate = add_channel(core, d.id, 1, "Gate").await;
    let lobby = add_channel(core, d.id, 2, "Lobby").await;
    repo::set_device_status(&core.db, d.id, "online", "").await.unwrap();
    repo::set_device_clock(&core.db, d.id, Some(SKEW)).await.unwrap();

    assert_eq!(pass(core, true).await.unwrap(), 1);
    let events = health_events(core).await;
    assert_eq!(kinds(&events), vec![kind::RECORDER_DISK_ERROR, kind::RECORDING_MISSING]);
    let missing = events.iter().find(|e| e.kind == kind::RECORDING_MISSING).unwrap();
    assert_eq!((missing.device_id, missing.channel_id), (Some(d.id), Some(lobby.id)));
    assert_eq!(missing.severity, "critical");
    let disk_event = events.iter().find(|e| e.kind == kind::RECORDER_DISK_ERROR).unwrap();
    assert!(disk_event.message.contains("hdd2 (error)"), "{}", disk_event.message);

    // The command reports the same.
    let r = crate::api::recording_health::recording_health(core, &f.admin.token).await.unwrap();
    assert_eq!(r.devices.len(), 1);
    let dev = &r.devices[0];
    assert_eq!((dev.state, dev.clock_skew_known), ("problem", true));
    assert!(dev.checked_at.is_some());
    let disk = dev.disk.as_ref().unwrap();
    assert_eq!(disk.status, DiskStatus::Error);
    assert_eq!(disk.disks.len(), 2);
    assert_eq!(dev.channels.len(), 2);
    assert_eq!((dev.channels[0].channel_id, dev.channels[0].recording), (gate.id, Recording::Ok));
    assert_eq!((dev.channels[1].channel_id, dev.channels[1].recording), (lobby.id, Recording::Missing));
    // Shown in this computer's time: the recorder's time minus its skew.
    let last =
        NaiveDateTime::parse_from_str(dev.channels[0].last_recording_end.as_deref().unwrap(), TIME_FORMAT).unwrap();
    let pc_now = chrono::Local::now().naive_local();
    assert!((pc_now - last).num_seconds().abs() < 120, "last end {last} vs now {pc_now}");
    assert_eq!(
        (r.summary.channels_ok, r.summary.channels_missing, r.summary.disk_problems, r.summary.devices_with_problems),
        (1, 1, 1, 1)
    );
    let json = serde_json::to_value(&r).unwrap();
    assert_eq!(json["devices"][0]["channels"][1]["recording"], "missing");
    assert_eq!(json["devices"][0]["disk"]["status"], "error");

    // Same state again: no new events.
    pass(core, true).await.unwrap();
    assert_eq!(health_events(core).await.len(), 2);

    // The silent camera starts recording: one "restored" event.
    second.store(true, Ordering::SeqCst);
    pass(core, true).await.unwrap();
    let events = health_events(core).await;
    assert_eq!(events.iter().filter(|e| e.kind == kind::RECORDING_RESTORED).count(), 1);
    assert_eq!(events.len(), 3);
}

#[tokio::test]
async fn devices_not_due_offline_or_rejecting_are_not_contacted() {
    let f = testkit::fixture().await;
    let core = &f.core;
    // Offline (nothing listening, so the supervisor agrees): not checked.
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_port = free.local_addr().unwrap().port();
    drop(free);
    let d = repo::create_device(&core.db, hik_input(dead_port)).await.unwrap();
    add_channel(core, d.id, 1, "Gate").await;
    repo::set_device_status(&core.db, d.id, "offline", "no response").await.unwrap();
    assert_eq!(pass(core, false).await.unwrap(), 0);
    let r = report(core, None).await.unwrap();
    assert_eq!(r.devices[0].state, "not_checked");
    assert!(r.devices[0].detail.contains("offline"));

    // The recorder comes back: checked once, then not again until the
    // interval passes.
    let (port, hits) = recorder(hikvision_recorder(Arc::new(AtomicBool::new(true)), true), false).await;
    let mut input = hik_input(port);
    input.password = None;
    repo::update_device(&core.db, d.id, input).await.unwrap();
    repo::set_device_status(&core.db, d.id, "online", "").await.unwrap();
    assert_eq!(pass(core, false).await.unwrap(), 1);
    let after_first = hits.load(Ordering::SeqCst);
    assert!(after_first > 0);
    assert_eq!(pass(core, false).await.unwrap(), 0);
    assert_eq!(hits.load(Ordering::SeqCst), after_first);

    // Turned off in settings: nothing is checked.
    settings::set(&core.db, settings::RECORDING_HEALTH_CHECK, "false").await.unwrap();
    assert_eq!(pass(core, true).await.unwrap(), 0);
    assert!(!report(core, None).await.unwrap().enabled);
}

#[tokio::test]
async fn a_rejected_password_stops_further_logins() {
    let f = testkit::fixture().await;
    let core = &f.core;
    let (port, hits) = recorder(hikvision_recorder(Arc::new(AtomicBool::new(true)), true), true).await;
    let d = repo::create_device(&core.db, hik_input(port)).await.unwrap();
    for n in 1..=4 {
        add_channel(core, d.id, n, &format!("Cam {n}")).await;
    }
    repo::set_device_status(&core.db, d.id, "online", "").await.unwrap();
    pass(core, true).await.unwrap();
    // One challenge and one rejected answer: the other channels and the
    // disk are not tried.
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    let r = report(core, None).await.unwrap();
    assert_eq!(r.devices[0].state, "not_checked");
    assert!(r.devices[0].channels.iter().all(|c| c.recording == Recording::Unknown));
    assert!(health_events(core).await.is_empty(), "a refused login is not 'not recording'");

    // Even forced and still marked online, no further login.
    pass(core, true).await.unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    // New settings (a new password) allow checks again.
    tokio::time::sleep(Duration::from_millis(5)).await;
    let mut input = hik_input(port);
    input.password = Some("pw-2".into());
    repo::update_device(&core.db, d.id, input).await.unwrap();
    repo::set_device_status(&core.db, d.id, "online", "").await.unwrap();
    pass(core, true).await.unwrap();
    assert!(hits.load(Ordering::SeqCst) > 2);
}

#[tokio::test]
async fn command_needs_view_permission_and_respects_camera_scope() {
    let f = testkit::fixture().await;
    let core = &f.core;
    let (port, _) = recorder(hikvision_recorder(Arc::new(AtomicBool::new(false)), true), false).await;
    let d = repo::create_device(&core.db, hik_input(port)).await.unwrap();
    let gate = add_channel(core, d.id, 1, "Gate").await;
    let lobby = add_channel(core, d.id, 2, "Lobby").await;
    repo::set_device_status(&core.db, d.id, "online", "").await.unwrap();
    repo::set_device_clock(&core.db, d.id, Some(SKEW)).await.unwrap();
    pass(core, true).await.unwrap();

    let gate_only = f.user_with("guard", &[p::LIVE_VIEW], &[gate.id]).await;
    let r = crate::api::recording_health::recording_health(core, &gate_only.token).await.unwrap();
    let ids: Vec<i64> = r.devices[0].channels.iter().map(|c| c.channel_id).collect();
    assert_eq!(ids, vec![gate.id]);
    assert_eq!((r.summary.channels_ok, r.summary.channels_missing), (1, 0));

    let playback = f.user_with("reviewer", &[p::PLAYBACK_VIEW], &[lobby.id]).await;
    let r = crate::api::recording_health::recording_health(core, &playback.token).await.unwrap();
    assert_eq!(r.devices[0].channels[0].recording, Recording::Missing);

    // A role that sees none of this recorder's cameras does not see it.
    let other = f.user_with("elsewhere", &[p::LIVE_VIEW], &[]).await;
    let r = crate::api::recording_health::recording_health(core, &other.token).await.unwrap();
    assert!(r.devices.is_empty());

    let none = f.user_with("nobody", &[p::EVENTS_VIEW], &[gate.id]).await;
    assert!(matches!(
        crate::api::recording_health::recording_health(core, &none.token).await,
        Err(AppError::Forbidden(_))
    ));
    assert!(crate::api::recording_health::recording_health(core, "bogus").await.is_err());
}
