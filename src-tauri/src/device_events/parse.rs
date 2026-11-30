//! Parsers for recorder alarm streams.
//!
//! - Dahua `eventManager.cgi?action=attach`: `multipart/x-mixed-replace`,
//!   each part holds lines like `Code=VideoMotion;action=Start;index=0`
//!   (index is the 0-based channel), or `Heartbeat`.
//! - Hikvision `/ISAPI/Event/notification/alertStream`: `multipart/mixed`,
//!   each part an `EventNotificationAlert` XML document. Some firmware
//!   sends the documents back to back without multipart framing.
//!
//! Input comes from the network in arbitrary chunks, so the splitter
//! buffers across reads, and each part is size-limited: an oversized part
//! (for example a snapshot picture attached to a smart event) is skipped
//! whole, never buffered.

use crate::devices::drivers::hikvision::IP_CHANNEL_OFFSET;
use crate::devices::onvif::xml;
use crate::events::kind;

/// Largest part kept. Alarm texts are a few hundred bytes; anything far
/// larger is a picture or garbage.
pub const MAX_PART_BYTES: usize = 64 * 1024;

const HIK_END_TAG: &[u8] = b"</EventNotificationAlert>";

enum Split {
    /// Parts separated by a multipart delimiter line (`--boundary`).
    Before(Vec<u8>),
    /// Back-to-back documents, each ending with this tag (kept).
    After(&'static [u8]),
}

/// Splits a byte stream into parts, across arbitrary read boundaries.
pub struct PartSplitter {
    split: Split,
    buf: Vec<u8>,
    /// Inside an oversized part: drop bytes until the next delimiter.
    discarding: bool,
    /// For multipart: whether the first delimiter has been seen (anything
    /// before it is preamble).
    started: bool,
    /// The part being received was already delivered (complete by its
    /// `Content-Length`) before its closing delimiter arrived.
    emitted: bool,
    /// How many oversized parts were skipped.
    pub oversized: u64,
}

/// The multipart boundary from a `Content-Type` header, if any.
pub fn boundary(content_type: &str) -> Option<String> {
    content_type.split(';').skip(1).find_map(|p| {
        let (k, v) = p.split_once('=')?;
        if !k.trim().eq_ignore_ascii_case("boundary") {
            return None;
        }
        let v = v.trim().trim_matches('"').trim();
        (!v.is_empty()).then(|| v.to_string())
    })
}

impl PartSplitter {
    /// A splitter for a multipart stream with this boundary. Devices
    /// disagree on whether the header's boundary already starts with
    /// `--`, so the leading dashes are normalised.
    pub fn multipart(boundary: &str) -> PartSplitter {
        let marker = format!("--{}", boundary.trim_start_matches('-'));
        PartSplitter::new(Split::Before(marker.into_bytes()))
    }

    /// A splitter for Hikvision alert documents sent without framing.
    pub fn hikvision_documents() -> PartSplitter {
        PartSplitter::new(Split::After(HIK_END_TAG))
    }

    fn new(split: Split) -> PartSplitter {
        PartSplitter { split, buf: Vec::new(), discarding: false, started: false, emitted: false, oversized: 0 }
    }

    /// The part being received, when it is already complete. Recorders send
    /// the delimiter that ends a part only with the next part (for Dahua,
    /// the next heartbeat, 5 s later), so waiting for it would delay every
    /// alarm. A part is complete once its `Content-Length` bytes are in, or,
    /// without a length, once it holds a whole Hikvision alert.
    fn complete_part(&mut self) -> Option<String> {
        if !matches!(self.split, Split::Before(_)) || !self.started || self.discarding || self.emitted {
            return None;
        }
        let text = String::from_utf8_lossy(&self.buf);
        let rest = text.trim_start_matches(['\r', '\n']);
        let (head, body) = header_end(rest)?;
        if !head.lines().all(is_header_line) {
            return None;
        }
        let length = head.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim().eq_ignore_ascii_case("content-length").then(|| v.trim().parse::<usize>().ok()).flatten()
        });
        let complete = match length {
            Some(n) if n > 0 => body.len() >= n,
            _ => body.contains("</EventNotificationAlert>"),
        };
        if !complete {
            return None;
        }
        self.emitted = true;
        // The read may already carry the start of the next delimiter.
        let body = match body.find("\n--") {
            Some(i) => &body[..i],
            None => body,
        };
        let body = body.trim();
        (!body.is_empty()).then(|| body.to_string())
    }

    /// Feeds bytes and returns the bodies of the parts completed so far,
    /// with any part headers removed. Empty parts are dropped.
    pub fn push(&mut self, data: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(data);
        let mut out = Vec::new();
        loop {
            let (delim, keep_delim) = match &self.split {
                Split::Before(m) => (m.as_slice(), false),
                Split::After(t) => (*t, true),
            };
            let Some(i) = find(&self.buf, delim) else {
                if self.buf.len() > MAX_PART_BYTES {
                    // Keep only what could be the start of a delimiter.
                    let keep = delim.len().saturating_sub(1);
                    let cut = self.buf.len() - keep;
                    self.buf.drain(..cut);
                    if !self.discarding {
                        self.discarding = true;
                        self.oversized += 1;
                    }
                }
                break;
            };
            let end = i + delim.len();
            let part: Vec<u8> = if keep_delim { self.buf[..end].to_vec() } else { self.buf[..i].to_vec() };
            self.buf.drain(..end);
            let was_discarding = std::mem::replace(&mut self.discarding, false);
            let was_emitted = std::mem::replace(&mut self.emitted, false);
            let first = !std::mem::replace(&mut self.started, true) && !keep_delim;
            if was_emitted {
                continue;
            }
            if was_discarding || first || part.len() > MAX_PART_BYTES {
                if part.len() > MAX_PART_BYTES && !was_discarding {
                    self.oversized += 1;
                }
                continue;
            }
            if let Some(body) = part_body(&String::from_utf8_lossy(&part)) {
                out.push(body);
            }
        }
        out.extend(self.complete_part());
        out
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// The body of one part: the text after its header block (when it has
/// one), trimmed. `None` for an empty part or the closing `--`.
fn part_body(part: &str) -> Option<String> {
    let part = part.trim_start_matches(['\r', '\n']);
    if part.starts_with("--") && part[2..].trim().is_empty() {
        return None;
    }
    let body = match header_end(part) {
        Some((head, rest)) if head.lines().all(is_header_line) => rest,
        _ => part,
    };
    let body = body.trim();
    (!body.is_empty()).then(|| body.to_string())
}

fn header_end(s: &str) -> Option<(&str, &str)> {
    let crlf = s.find("\r\n\r\n").map(|i| (i, 4));
    let lf = s.find("\n\n").map(|i| (i, 2));
    let (i, n) = match (crlf, lf) {
        (Some(a), Some(b)) => {
            if a.0 <= b.0 {
                a
            } else {
                b
            }
        }
        (a, b) => a.or(b)?,
    };
    Some((&s[..i], &s[i + n..]))
}

fn is_header_line(line: &str) -> bool {
    let line = line.trim_end_matches('\r');
    match line.split_once(':') {
        Some((name, _)) => !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        None => false,
    }
}

/// One alarm as the device reported it, before mapping to channels.
#[derive(Debug, Clone, PartialEq)]
pub struct RawAlarm {
    /// The vendor's event code (`VideoMotion`, `VMD`...).
    pub code: String,
    /// Start of the condition (Dahua `Start`/`Pulse`, Hikvision `active`).
    pub active: bool,
    /// The vendor's own state word (`Start`, `Stop`, `active`...).
    pub state: String,
    /// Channel numbers to try, in order, against `channels.channel_number`.
    pub channel_candidates: Vec<i64>,
    /// Vendor details kept with the event.
    pub details: serde_json::Value,
}

/// True for the `Heartbeat` part a Dahua stream sends every few seconds
/// when the firmware honours `heartbeat=`.
pub fn is_dahua_heartbeat(part: &str) -> bool {
    part.trim().eq_ignore_ascii_case("heartbeat")
}

/// Parses one Dahua part. Heartbeats and lines without a code give
/// nothing; a part may carry more than one event.
pub fn dahua(body: &str) -> Vec<RawAlarm> {
    let mut out = Vec::new();
    for line in body.lines() {
        let line = line.trim();
        if !line.starts_with("Code=") {
            continue;
        }
        let mut code = "";
        let mut action = "";
        let mut index: Option<i64> = None;
        for field in line.split(';') {
            // `data=` starts a JSON document that runs over several lines.
            if field.starts_with("data=") {
                break;
            }
            let Some((k, v)) = field.split_once('=') else { continue };
            match k.trim() {
                "Code" => code = v.trim(),
                "action" => action = v.trim(),
                "index" => index = v.trim().parse().ok(),
                _ => {}
            }
        }
        if code.is_empty() {
            continue;
        }
        let active = matches!(action, "Start" | "Pulse");
        let channel_candidates = index.filter(|i| *i >= 0).map(|i| vec![i + 1]).unwrap_or_default();
        out.push(RawAlarm {
            code: code.to_string(),
            active,
            state: action.to_string(),
            channel_candidates,
            details: serde_json::json!({ "vendor": "dahua", "code": code, "action": action, "index": index }),
        });
    }
    out
}

/// Parses one Hikvision part. `None` for parts that are not alerts
/// (pictures), for malformed XML, and for the `videoloss`/`inactive`
/// heartbeat that firmware V4.30 sends every few seconds.
pub fn hikvision(body: &str) -> Option<RawAlarm> {
    let body = body.trim();
    if !body.starts_with('<') || body.len() > MAX_PART_BYTES {
        return None;
    }
    let doc = xml::parse(body).ok()?;
    if doc.name != "EventNotificationAlert" {
        return None;
    }
    let code = doc.child_text("eventType").trim().to_string();
    let state = doc.child_text("eventState").trim().to_string();
    if code.is_empty() {
        return None;
    }
    let active = !state.eq_ignore_ascii_case("inactive");
    if code.eq_ignore_ascii_case("videoloss") && !active {
        return None;
    }
    let num = |name: &str| doc.child_text(name).trim().parse::<i64>().ok().filter(|n| *n > 0);
    let channel = num("channelID");
    let dynamic = num("dynChannelID");
    // The recorder's logical channel number first; then, for IP cameras
    // on a hybrid DVR that report only their proxy number, the number this
    // application stores for them (offset 32), then the plain number.
    let mut channel_candidates: Vec<i64> = channel.into_iter().collect();
    if let Some(d) = dynamic {
        for n in [d + IP_CHANNEL_OFFSET, d] {
            if !channel_candidates.contains(&n) {
                channel_candidates.push(n);
            }
        }
    }
    let description = doc.child_text("eventDescription");
    let input_port = num("inputIOPortID");
    Some(RawAlarm {
        code: code.clone(),
        active,
        state: state.clone(),
        channel_candidates,
        details: serde_json::json!({
            "vendor": "hikvision",
            "code": code,
            "state": state,
            "channel_id": channel,
            "dyn_channel_id": dynamic,
            "input_port": input_port,
            "description": description.trim(),
        }),
    })
}

/// How an alarm is recorded in Sentravue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Class {
    pub kind: &'static str,
    pub severity: &'static str,
    /// Operator-facing wording, e.g. "Motion detected".
    pub label: &'static str,
    /// Whether the event belongs to a camera channel (otherwise to the
    /// whole recorder; an alarm input number is not a video channel).
    pub per_channel: bool,
}

const fn class(kind: &'static str, severity: &'static str, label: &'static str, per_channel: bool) -> Class {
    Class { kind, severity, label, per_channel }
}

/// Maps a vendor code to a Sentravue event class. `None` for codes that are
/// not alarms (Dahua's `[All]` also reports file writes, time changes and
/// similar housekeeping), which are dropped.
pub fn classify(vendor: &str, code: &str) -> Option<Class> {
    let c = code.to_ascii_lowercase();
    let motion = class(kind::MOTION, "info", "Motion detected", true);
    let video_loss = class(kind::DEVICE_VIDEO_LOSS, "warning", "Video loss reported by the recorder", true);
    let tamper = class(kind::TAMPER, "warning", "Camera tampering", true);
    let alarm_input = class(kind::ALARM_INPUT, "warning", "Alarm input triggered", false);
    let disk_full = class(kind::DISK_FULL, "warning", "Recorder disk full", false);
    let disk_error = class(kind::DISK_ERROR, "critical", "Recorder disk error", false);
    let illegal = class(kind::ILLEGAL_ACCESS, "warning", "Illegal access attempt", false);
    let ip_conflict = class(kind::IP_CONFLICT, "warning", "IP address conflict", false);
    let net_down = class(kind::NETWORK_DOWN, "warning", "Recorder network disconnected", false);
    let rec_fail = class(kind::RECORD_FAILURE, "critical", "Recording failed", true);
    let line = class(kind::LINE_CROSS, "warning", "Line crossing", true);
    let intrusion = class(kind::INTRUSION, "warning", "Intrusion", true);
    let face = class(kind::FACE, "info", "Face detected", true);
    let found = match vendor {
        "dahua" => match c.as_str() {
            "videomotion" | "smartmotionhuman" | "smartmotionvehicle" => motion,
            "videoloss" => video_loss,
            "videoblind" | "videoabnormaldetection" => tamper,
            "alarmlocal" | "alarmextended" => alarm_input,
            "storagelowspace" | "storagefull" => disk_full,
            "storagenotexist" | "storagefailure" | "storageabnormal" => disk_error,
            "loginfailure" => illegal,
            "ipconflict" | "macconflict" => ip_conflict,
            "netabort" => net_down,
            "recordfailure" => rec_fail,
            "crosslinedetection" => line,
            "crossregiondetection" => intrusion,
            "facedetection" | "facerecognition" => face,
            _ => return None,
        },
        "hikvision" => match c.as_str() {
            "vmd" => motion,
            "videoloss" => video_loss,
            "shelteralarm" | "tamperdetection" => tamper,
            "io" => alarm_input,
            "diskfull" | "hdfull" => disk_full,
            "diskerror" | "hderror" | "nohd" => disk_error,
            "illaccess" => illegal,
            "ipconflict" => ip_conflict,
            "nicbroken" => net_down,
            "recordexception" | "recordingexception" => rec_fail,
            "linedetection" => line,
            "fielddetection" | "regionentrance" => intrusion,
            "facedetection" | "facesnap" => face,
            _ => return None,
        },
        _ => return None,
    };
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAHUA_STREAM: &str = "--myboundary\r\n\
        Content-Type: text/plain\r\n\
        Content-Length: 9\r\n\r\n\
        Heartbeat\r\n\r\n\
        --myboundary\r\n\
        Content-Type: text/plain\r\n\
        Content-Length: 39\r\n\r\n\
        Code=VideoMotion;action=Start;index=0\r\n\r\n\
        --myboundary\r\n\
        Content-Type: text/plain\r\n\
        Content-Length: 120\r\n\r\n\
        Code=CrossLineDetection;action=Start;index=3;data={\n   \"Class\" : \"Normal\",\n   \"Name\" : \"Rule1\"\n}\r\n\r\n\
        --myboundary\r\n\
        Content-Type: text/plain\r\n\
        Content-Length: 38\r\n\r\n\
        Code=VideoMotion;action=Stop;index=0\r\n\r\n\
        --myboundary\r\n";

    fn all_parts(splitter: &mut PartSplitter, data: &[u8], chunk: usize) -> Vec<String> {
        data.chunks(chunk).flat_map(|c| splitter.push(c)).collect()
    }

    #[test]
    fn boundary_from_content_type() {
        assert_eq!(boundary("multipart/x-mixed-replace; boundary=myboundary").as_deref(), Some("myboundary"));
        assert_eq!(boundary("multipart/mixed; boundary=\"boundary\"").as_deref(), Some("boundary"));
        assert_eq!(boundary("multipart/mixed;Boundary=--x;charset=utf-8").as_deref(), Some("--x"));
        assert_eq!(boundary("application/xml"), None);
    }

    #[test]
    fn dahua_parts_survive_any_chunking() {
        let whole = all_parts(&mut PartSplitter::multipart("myboundary"), DAHUA_STREAM.as_bytes(), usize::MAX);
        assert_eq!(whole.len(), 4);
        assert_eq!(whole[0], "Heartbeat");
        for size in [1, 2, 3, 7, 13, 64] {
            let parts = all_parts(&mut PartSplitter::multipart("myboundary"), DAHUA_STREAM.as_bytes(), size);
            assert_eq!(parts, whole, "chunk size {size}");
        }
    }

    #[test]
    fn dahua_events_heartbeats_and_channels() {
        let parts = all_parts(&mut PartSplitter::multipart("myboundary"), DAHUA_STREAM.as_bytes(), 5);
        let events: Vec<RawAlarm> = parts.iter().flat_map(|p| dahua(p)).collect();
        assert_eq!(events.len(), 3, "the heartbeat yields nothing");
        assert_eq!(events[0].code, "VideoMotion");
        assert!(events[0].active);
        assert_eq!(events[0].channel_candidates, vec![1], "index 0 is channel 1");
        assert_eq!(events[1].code, "CrossLineDetection");
        assert_eq!(events[1].channel_candidates, vec![4]);
        assert!(!events[2].active, "Stop ends the condition");
        assert_eq!(events[2].state, "Stop");
    }

    #[test]
    fn dahua_part_without_headers_and_with_two_codes() {
        let e = dahua("Code=AlarmLocal;action=Pulse;index=2\r\nCode=StorageFailure;action=Start;index=0");
        assert_eq!(e.len(), 2);
        assert!(e[0].active, "Pulse is a one-off alarm");
        assert_eq!(e[1].code, "StorageFailure");
        assert!(dahua("Heartbeat").is_empty());
        assert!(dahua("Code=;action=Start").is_empty());
        assert!(dahua("garbage;;;===").is_empty());
        assert_eq!(dahua("Code=VideoLoss;action=Start;index=x")[0].channel_candidates, Vec::<i64>::new());
    }

    fn hik_alert(event_type: &str, state: &str, channel: &str) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n\
             <EventNotificationAlert version=\"2.0\" xmlns=\"http://www.hikvision.com/ver20/XMLSchema\">\r\n\
             <ipAddress>192.0.2.27</ipAddress>\r\n<portNo>80</portNo>\r\n<protocol>HTTP</protocol>\r\n\
             <macAddress>00:00:5e:00:53:01</macAddress>\r\n{channel}\r\n\
             <dateTime>2026-11-16T13:45:00+05:30</dateTime>\r\n<activePostCount>1</activePostCount>\r\n\
             <eventType>{event_type}</eventType>\r\n<eventState>{state}</eventState>\r\n\
             <eventDescription>{event_type} alarm</eventDescription>\r\n</EventNotificationAlert>\r\n"
        )
    }

    fn hik_part(xml: &str) -> String {
        format!(
            "--boundary\r\nContent-Type: application/xml; charset=\"UTF-8\"\r\nContent-Length: {}\r\n\r\n{xml}\r\n",
            xml.len()
        )
    }

    #[test]
    fn hikvision_multipart_with_heartbeats_pictures_and_garbage() {
        let mut stream = String::new();
        stream += &hik_part(&hik_alert("videoloss", "inactive", "<channelID>1</channelID>"));
        stream += &hik_part(&hik_alert("VMD", "active", "<channelID>2</channelID>"));
        stream +=
            "--boundary\r\nContent-Type: application/xml\r\n\r\n<EventNotificationAlert><eventType>VMD</broken>\r\n";
        stream += &hik_part(&hik_alert("diskfull", "active", ""));
        stream += &hik_part(&hik_alert("VMD", "active", "<channelID>5</channelID><dynChannelID>1</dynChannelID>"));
        let mut splitter = PartSplitter::multipart("boundary");
        // A picture far larger than the part limit, between two alerts.
        let mut bytes = stream.into_bytes();
        let picture_at = bytes.len();
        let mut picture = b"--boundary\r\nContent-Type: image/jpeg\r\n\r\n".to_vec();
        picture.extend(std::iter::repeat_n(0xFFu8, MAX_PART_BYTES * 3));
        picture.extend_from_slice(b"\r\n");
        bytes.splice(picture_at..picture_at, picture);
        bytes.extend_from_slice(hik_part(&hik_alert("linedetection", "active", "<channelID>3</channelID>")).as_bytes());
        bytes.extend_from_slice(b"--boundary--\r\n");
        let parts = all_parts(&mut splitter, &bytes, 4096);
        assert_eq!(splitter.oversized, 1, "the picture was skipped");
        let alerts: Vec<RawAlarm> = parts.iter().filter_map(|p| hikvision(p)).collect();
        let codes: Vec<&str> = alerts.iter().map(|a| a.code.as_str()).collect();
        assert_eq!(codes, ["VMD", "diskfull", "VMD", "linedetection"], "heartbeat and broken XML dropped");
        assert_eq!(alerts[0].channel_candidates, vec![2]);
        assert!(alerts[1].channel_candidates.is_empty());
        assert_eq!(alerts[2].channel_candidates, vec![5, 33, 1]);
        assert_eq!(alerts[3].channel_candidates, vec![3]);
        assert_eq!(alerts[0].details["description"], "VMD alarm");
    }

    #[test]
    fn hikvision_documents_without_framing() {
        let stream = format!(
            "{}{}",
            hik_alert("VMD", "active", "<channelID>1</channelID>"),
            hik_alert("shelteralarm", "inactive", "<channelID>4</channelID>")
        );
        let mut splitter = PartSplitter::hikvision_documents();
        let parts = all_parts(&mut splitter, stream.as_bytes(), 11);
        let alerts: Vec<RawAlarm> = parts.iter().filter_map(|p| hikvision(p)).collect();
        assert_eq!(alerts.len(), 2);
        assert!(alerts[0].active);
        assert!(!alerts[1].active, "inactive ends the condition (and is not a heartbeat)");
    }

    #[test]
    fn hikvision_ignores_non_alerts() {
        assert!(hikvision("not xml").is_none());
        assert!(hikvision("<ResponseStatus><statusCode>4</statusCode></ResponseStatus>").is_none());
        assert!(hikvision("<EventNotificationAlert><eventState>active</eventState></EventNotificationAlert>").is_none());
    }

    #[test]
    fn oversized_part_without_any_delimiter_does_not_grow_the_buffer() {
        let mut s = PartSplitter::multipart("myboundary");
        for _ in 0..50 {
            assert!(s.push(&[b'x'; 8192]).is_empty());
        }
        assert!(s.buf.len() <= MAX_PART_BYTES + 8192);
        assert_eq!(s.oversized, 1);
        let parts = s.push(b"--myboundary\r\n\r\nCode=VideoLoss;action=Start;index=1\r\n--myboundary\r\n");
        assert_eq!(parts, vec!["Code=VideoLoss;action=Start;index=1".to_string()]);
    }

    #[test]
    fn a_part_is_released_without_waiting_for_the_next_delimiter() {
        // The recorder sends the next delimiter only with the next part;
        // the alarm must not wait for it.
        let mut s = PartSplitter::multipart("myboundary");
        let mut got = Vec::new();
        for b in b"--myboundary\r\nContent-Type: text/plain\r\nContent-Length: 37\r\n\r\nCode=VideoMotion;action=Start;index=0"
        {
            got.extend(s.push(&[*b]));
        }
        assert_eq!(got, vec!["Code=VideoMotion;action=Start;index=0".to_string()]);
        // Its trailing blank line and delimiter do not deliver it twice.
        assert!(s.push(b"\r\n\r\n--myboundary\r\n").is_empty());
        // Without a length, a whole Hikvision alert is complete.
        let mut h = PartSplitter::multipart("boundary");
        let alert =
            "--boundary\r\nContent-Type: application/xml\r\n\r\n<EventNotificationAlert><eventType>VMD</eventType>\
                     <eventState>active</eventState></EventNotificationAlert>";
        let parts = h.push(alert.as_bytes());
        assert_eq!(parts.len(), 1);
        assert_eq!(hikvision(&parts[0]).unwrap().code, "VMD");
        assert!(h.push(b"\r\n--boundary\r\n").is_empty());
    }

    #[test]
    fn classification() {
        assert_eq!(classify("dahua", "VideoMotion").unwrap().kind, kind::MOTION);
        assert_eq!(classify("dahua", "VideoBlind").unwrap().kind, kind::TAMPER);
        assert!(!classify("dahua", "AlarmLocal").unwrap().per_channel, "an alarm input is not a camera");
        assert_eq!(classify("dahua", "StorageFailure").unwrap().severity, "critical");
        assert_eq!(classify("hikvision", "VMD").unwrap().kind, kind::MOTION);
        assert_eq!(classify("hikvision", "fielddetection").unwrap().kind, kind::INTRUSION);
        assert_eq!(classify("hikvision", "nicbroken").unwrap().kind, kind::NETWORK_DOWN);
        assert!(classify("dahua", "NewFile").is_none(), "housekeeping codes are dropped");
        assert!(classify("dahua", "TimeChange").is_none());
        assert!(classify("onvif", "VMD").is_none());
    }
}
