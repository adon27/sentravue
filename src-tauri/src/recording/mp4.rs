//! Fragmented MP4 (ISO BMFF) writer for recordings.
//!
//! The encoded stream is stored as received: no decoding or re-encoding.
//! The file is an initialisation segment (`ftyp` + `moov`) followed by
//! self-contained fragments (`moof` + `mdat`). A recording interrupted by a
//! crash or power loss stays playable up to its last complete fragment.

pub const TIMESCALE: u32 = 90_000;

fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 8);
    out.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out
}

/// A "full box": version and flags precede the body.
fn full(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(body.len() + 4);
    b.push(version);
    b.extend_from_slice(&flags.to_be_bytes()[1..]);
    b.extend_from_slice(body);
    boxed(kind, &b)
}

const MATRIX: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];

fn matrix() -> Vec<u8> {
    MATRIX.iter().flat_map(|v| v.to_be_bytes()).collect()
}

/// Builds the initialisation segment for one video track.
/// `sample_entry` is a complete `avc1`/`hvc1` box.
pub fn init_segment(sample_entry: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut ftyp = Vec::new();
    ftyp.extend_from_slice(b"isom");
    ftyp.extend_from_slice(&0x200u32.to_be_bytes());
    for brand in [b"isom", b"iso6", b"mp41"] {
        ftyp.extend_from_slice(brand);
    }

    let mut mvhd = Vec::new();
    mvhd.extend_from_slice(&[0; 8]); // creation, modification
    mvhd.extend_from_slice(&TIMESCALE.to_be_bytes());
    mvhd.extend_from_slice(&0u32.to_be_bytes()); // duration: unknown (fragmented)
    mvhd.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // rate 1.0
    mvhd.extend_from_slice(&0x0100u16.to_be_bytes()); // volume
    mvhd.extend_from_slice(&[0; 10]);
    mvhd.extend_from_slice(&matrix());
    mvhd.extend_from_slice(&[0; 24]);
    mvhd.extend_from_slice(&2u32.to_be_bytes()); // next track id

    let mut tkhd = Vec::new();
    tkhd.extend_from_slice(&[0; 8]);
    tkhd.extend_from_slice(&1u32.to_be_bytes()); // track id
    tkhd.extend_from_slice(&[0; 4]);
    tkhd.extend_from_slice(&0u32.to_be_bytes()); // duration
    tkhd.extend_from_slice(&[0; 8]);
    tkhd.extend_from_slice(&[0; 8]); // layer, alternate group, volume, reserved
    tkhd.extend_from_slice(&matrix());
    tkhd.extend_from_slice(&(width << 16).to_be_bytes());
    tkhd.extend_from_slice(&(height << 16).to_be_bytes());

    let mut mdhd = Vec::new();
    mdhd.extend_from_slice(&[0; 8]);
    mdhd.extend_from_slice(&TIMESCALE.to_be_bytes());
    mdhd.extend_from_slice(&0u32.to_be_bytes());
    mdhd.extend_from_slice(&0x55C4u16.to_be_bytes()); // language "und"
    mdhd.extend_from_slice(&[0; 2]);

    let mut hdlr = Vec::new();
    hdlr.extend_from_slice(&[0; 4]);
    hdlr.extend_from_slice(b"vide");
    hdlr.extend_from_slice(&[0; 12]);
    hdlr.extend_from_slice(b"Sentravue\0");

    let vmhd = full(b"vmhd", 0, 1, &[0; 8]);
    let url = full(b"url ", 0, 1, &[]);
    let mut dref = 1u32.to_be_bytes().to_vec();
    dref.extend_from_slice(&url);
    let dinf = boxed(b"dinf", &full(b"dref", 0, 0, &dref));

    let mut stsd = 1u32.to_be_bytes().to_vec();
    stsd.extend_from_slice(sample_entry);
    let mut stbl = full(b"stsd", 0, 0, &stsd);
    stbl.extend_from_slice(&full(b"stts", 0, 0, &0u32.to_be_bytes()));
    stbl.extend_from_slice(&full(b"stsc", 0, 0, &0u32.to_be_bytes()));
    stbl.extend_from_slice(&full(b"stsz", 0, 0, &[0; 8]));
    stbl.extend_from_slice(&full(b"stco", 0, 0, &0u32.to_be_bytes()));

    let mut minf = vmhd;
    minf.extend_from_slice(&dinf);
    minf.extend_from_slice(&boxed(b"stbl", &stbl));

    let mut mdia = full(b"mdhd", 0, 0, &mdhd);
    mdia.extend_from_slice(&full(b"hdlr", 0, 0, &hdlr));
    mdia.extend_from_slice(&boxed(b"minf", &minf));

    let mut trak = full(b"tkhd", 0, 3, &tkhd);
    trak.extend_from_slice(&boxed(b"mdia", &mdia));

    let mut trex = Vec::new();
    trex.extend_from_slice(&1u32.to_be_bytes()); // track id
    trex.extend_from_slice(&1u32.to_be_bytes()); // default sample description index
    trex.extend_from_slice(&[0; 12]); // default duration, size, flags

    let mut moov = full(b"mvhd", 0, 0, &mvhd);
    moov.extend_from_slice(&boxed(b"trak", &trak));
    moov.extend_from_slice(&boxed(b"mvex", &full(b"trex", 0, 0, &trex)));

    let mut out = boxed(b"ftyp", &ftyp);
    out.extend_from_slice(&boxed(b"moov", &moov));
    out
}

/// One encoded picture to be written.
pub struct Sample<'a> {
    pub data: &'a [u8],
    /// Decode time in `TIMESCALE` units, relative to the start of the file.
    pub time: u64,
    pub key: bool,
}

const FLAGS_KEY: u32 = 0x0200_0000; // depends on no other sample
const FLAGS_DELTA: u32 = 0x0101_0000; // depends on others; not a sync sample

/// Builds one fragment (`moof` + `mdat`). `end_time` is the decode time of
/// the picture that follows the fragment, which gives the last sample its
/// duration.
pub fn fragment(sequence: u32, samples: &[Sample<'_>], end_time: u64) -> Vec<u8> {
    assert!(!samples.is_empty());
    let mfhd = full(b"mfhd", 0, 0, &sequence.to_be_bytes());
    let tfhd = full(b"tfhd", 0, 0x02_0000, &1u32.to_be_bytes()); // default-base-is-moof
    let tfdt = full(b"tfdt", 1, 0, &samples[0].time.to_be_bytes());

    // data-offset, sample-duration, sample-size and sample-flags present.
    let trun_flags = 0x0001 | 0x0100 | 0x0200 | 0x0400;
    let trun_len = 8 + 4 + 4 + 4 + samples.len() * 12;
    let traf_len = 8 + tfhd.len() + tfdt.len() + trun_len;
    let moof_len = 8 + mfhd.len() + traf_len;

    let mut trun = Vec::with_capacity(trun_len);
    trun.extend_from_slice(&(samples.len() as u32).to_be_bytes());
    trun.extend_from_slice(&((moof_len + 8) as i32).to_be_bytes()); // first byte of mdat payload
    for (i, s) in samples.iter().enumerate() {
        let next = samples.get(i + 1).map(|n| n.time).unwrap_or(end_time);
        // Never write a zero or negative duration; players reject them.
        let duration = next.saturating_sub(s.time).clamp(1, u32::MAX as u64) as u32;
        trun.extend_from_slice(&duration.to_be_bytes());
        trun.extend_from_slice(&(s.data.len() as u32).to_be_bytes());
        trun.extend_from_slice(&(if s.key { FLAGS_KEY } else { FLAGS_DELTA }).to_be_bytes());
    }
    let trun = full(b"trun", 0, trun_flags, &trun);
    debug_assert_eq!(trun.len(), trun_len);

    let mut traf = tfhd;
    traf.extend_from_slice(&tfdt);
    traf.extend_from_slice(&trun);
    let mut moof = mfhd;
    moof.extend_from_slice(&boxed(b"traf", &traf));
    let moof = boxed(b"moof", &moof);
    debug_assert_eq!(moof.len(), moof_len);

    let payload: usize = samples.iter().map(|s| s.data.len()).sum();
    let mut out = Vec::with_capacity(moof.len() + 8 + payload);
    out.extend_from_slice(&moof);
    out.extend_from_slice(&((payload + 8) as u32).to_be_bytes());
    out.extend_from_slice(b"mdat");
    for s in samples {
        out.extend_from_slice(s.data);
    }
    out
}

/// Top-level box summary used by tests and integrity checks.
#[derive(Debug, PartialEq, Eq)]
pub struct Layout {
    pub boxes: Vec<(String, u64)>,
    pub fragments: u32,
    pub samples: u32,
    pub key_samples: u32,
    /// Total duration in `TIMESCALE` units.
    pub duration: u64,
}

fn children(data: &[u8]) -> Option<Vec<(&[u8], &[u8])>> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos + 8 <= data.len() {
        let size = u32::from_be_bytes(data[pos..pos + 4].try_into().ok()?) as usize;
        if size < 8 || pos + size > data.len() {
            return None;
        }
        out.push((&data[pos + 4..pos + 8], &data[pos + 8..pos + size]));
        pos += size;
    }
    (pos == data.len()).then_some(out)
}

/// Parses a file produced by this module. Returns `None` if the structure
/// is not what the writer produces (truncated or altered file).
pub fn inspect(data: &[u8]) -> Option<Layout> {
    let top = children(data)?;
    let mut layout = Layout { boxes: Vec::new(), fragments: 0, samples: 0, key_samples: 0, duration: 0 };
    let mut expect_mdat = None;
    for (kind, body) in &top {
        layout.boxes.push((String::from_utf8_lossy(kind).into_owned(), body.len() as u64 + 8));
        match *kind {
            b"moof" => {
                let traf = children(body)?.into_iter().find(|(k, _)| *k == b"traf")?.1;
                let parts = children(traf)?;
                let tfdt = parts.iter().find(|(k, _)| *k == b"tfdt")?.1;
                let base = u64::from_be_bytes(tfdt.get(4..12)?.try_into().ok()?);
                let trun = parts.iter().find(|(k, _)| *k == b"trun")?.1;
                let count = u32::from_be_bytes(trun.get(4..8)?.try_into().ok()?);
                let mut time = base;
                let mut bytes = 0u64;
                for i in 0..count as usize {
                    let e = trun.get(12 + i * 12..24 + i * 12)?;
                    time += u32::from_be_bytes(e[0..4].try_into().ok()?) as u64;
                    bytes += u32::from_be_bytes(e[4..8].try_into().ok()?) as u64;
                    if u32::from_be_bytes(e[8..12].try_into().ok()?) == FLAGS_KEY {
                        layout.key_samples += 1;
                    }
                }
                layout.fragments += 1;
                layout.samples += count;
                layout.duration = layout.duration.max(time);
                expect_mdat = Some(bytes);
            }
            b"mdat" => {
                // Every mdat must follow a moof and match its declared sizes.
                if expect_mdat.take()? != body.len() as u64 {
                    return None;
                }
            }
            _ => {}
        }
    }
    if expect_mdat.is_some() || top.first()?.0 != b"ftyp" || top.get(1)?.0 != b"moov" {
        return None;
    }
    Some(layout)
}

/// One `moof` + `mdat` pair: the unit the player appends.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct FragmentEntry {
    /// Byte offset of the `moof` box.
    pub offset: u64,
    /// Size of the `moof` and its `mdat` together.
    pub size: u64,
    /// Start and end in seconds from the beginning of the file.
    pub start: f64,
    pub end: f64,
}

/// Where the fragments of a recording are, for seeking during playback.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Index {
    /// Size of `ftyp` + `moov`, which must be appended before any fragment.
    pub init_size: u64,
    pub fragments: Vec<FragmentEntry>,
    /// Seconds covered by the complete fragments.
    pub duration: f64,
    pub samples: u64,
}

/// Largest `moof` accepted. Ours hold one sample table of at most a few
/// thousand entries, far below this.
const MAX_MOOF: u64 = 4 * 1024 * 1024;

/// Indexes a file produced by this module by reading box headers and the
/// small `moof` boxes only, so large files are not read into memory.
/// Stops at the first incomplete or unexpected box: a file cut short by a
/// crash is indexed up to its last complete fragment.
pub fn scan_index<R: std::io::Read + std::io::Seek>(file: &mut R, len: u64) -> std::io::Result<Option<Index>> {
    use std::io::SeekFrom;
    let header = |file: &mut R, at: u64| -> std::io::Result<Option<(u64, [u8; 4])>> {
        if at + 8 > len {
            return Ok(None);
        }
        let mut h = [0u8; 8];
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut h)?;
        let size = u32::from_be_bytes(h[0..4].try_into().expect("4 bytes")) as u64;
        if size < 8 || at + size > len {
            return Ok(None);
        }
        Ok(Some((size, h[4..8].try_into().expect("4 bytes"))))
    };
    let Some((ftyp, [b'f', b't', b'y', b'p'])) = header(file, 0)? else { return Ok(None) };
    let Some((moov, [b'm', b'o', b'o', b'v'])) = header(file, ftyp)? else { return Ok(None) };
    let init_size = ftyp + moov;
    let mut index = Index { init_size, fragments: Vec::new(), duration: 0.0, samples: 0 };
    let mut pos = init_size;
    let scale = TIMESCALE as f64;
    while let Some((size, kind)) = header(file, pos)? {
        if &kind != b"moof" || size > MAX_MOOF {
            break;
        }
        let mut body = vec![0u8; (size - 8) as usize];
        file.read_exact(&mut body)?;
        let Some((base, count, span, bytes)) = moof_summary(&body) else { break };
        let Some((mdat, [b'm', b'd', b'a', b't'])) = header(file, pos + size)? else { break };
        if mdat - 8 != bytes {
            break;
        }
        index.fragments.push(FragmentEntry {
            offset: pos,
            size: size + mdat,
            start: base as f64 / scale,
            end: (base + span) as f64 / scale,
        });
        index.duration = index.duration.max((base + span) as f64 / scale);
        index.samples += count as u64;
        pos += size + mdat;
    }
    Ok(Some(index))
}

/// (base decode time, sample count, total duration, total sample bytes) of a `moof` body.
fn moof_summary(body: &[u8]) -> Option<(u64, u32, u64, u64)> {
    let traf = children(body)?.into_iter().find(|(k, _)| *k == b"traf")?.1;
    let parts = children(traf)?;
    let tfdt = parts.iter().find(|(k, _)| *k == b"tfdt")?.1;
    let base = u64::from_be_bytes(tfdt.get(4..12)?.try_into().ok()?);
    let trun = parts.iter().find(|(k, _)| *k == b"trun")?.1;
    let count = u32::from_be_bytes(trun.get(4..8)?.try_into().ok()?);
    let (mut span, mut bytes) = (0u64, 0u64);
    for i in 0..count as usize {
        let e = trun.get(12 + i * 12..24 + i * 12)?;
        span += u32::from_be_bytes(e[0..4].try_into().ok()?) as u64;
        bytes += u32::from_be_bytes(e[4..8].try_into().ok()?) as u64;
    }
    Some((base, count, span, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> Vec<u8> {
        boxed(b"avc1", &[0u8; 78])
    }

    #[test]
    fn init_segment_structure() {
        let init = init_segment(&entry(), 640, 480);
        let top = children(&init).unwrap();
        assert_eq!(top.iter().map(|(k, _)| *k).collect::<Vec<_>>(), vec![b"ftyp", b"moov"]);
        let moov = children(top[1].1).unwrap();
        assert_eq!(moov.iter().map(|(k, _)| *k).collect::<Vec<_>>(), vec![b"mvhd", b"trak", b"mvex"]);
        // The sample entry is embedded unchanged.
        assert!(init.windows(entry().len()).any(|w| w == entry()));
        // Track dimensions are 16.16 fixed point at the end of tkhd.
        let trak = children(moov[1].1).unwrap();
        let tkhd = trak[0].1;
        assert_eq!(&tkhd[tkhd.len() - 8..], &[0x02, 0x80, 0, 0, 0x01, 0xE0, 0, 0]);
    }

    #[test]
    fn fragments_round_trip_through_inspect() {
        let mut file = init_segment(&entry(), 640, 480);
        let a = [1u8; 100];
        let b = [2u8; 10];
        file.extend_from_slice(&fragment(
            1,
            &[Sample { data: &a, time: 0, key: true }, Sample { data: &b, time: 9000, key: false }],
            18_000,
        ));
        file.extend_from_slice(&fragment(2, &[Sample { data: &a, time: 18_000, key: true }], 27_000));
        let l = inspect(&file).unwrap();
        assert_eq!((l.fragments, l.samples, l.key_samples, l.duration), (2, 3, 2, 27_000));
        assert_eq!(
            l.boxes.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
            vec!["ftyp", "moov", "moof", "mdat", "moof", "mdat"]
        );
    }

    #[test]
    fn data_offset_points_at_the_first_sample() {
        let a = [0xABu8; 5];
        let f = fragment(1, &[Sample { data: &a, time: 0, key: true }], 9000);
        let moof_len = u32::from_be_bytes(f[0..4].try_into().unwrap()) as usize;
        // trun data offset is relative to the start of the moof.
        let pos = f.windows(4).position(|w| w == b"trun").unwrap();
        let offset = i32::from_be_bytes(f[pos + 12..pos + 16].try_into().unwrap()) as usize;
        assert_eq!(offset, moof_len + 8);
        assert_eq!(&f[offset..offset + 5], &a);
    }

    #[test]
    fn durations_are_never_zero() {
        let a = [0u8; 1];
        // Two samples with the same timestamp, and an end time in the past.
        let f =
            fragment(1, &[Sample { data: &a, time: 500, key: true }, Sample { data: &a, time: 500, key: false }], 100);
        let mut file = init_segment(&entry(), 16, 16);
        file.extend_from_slice(&f);
        assert_eq!(inspect(&file).unwrap().duration, 502);
    }

    #[test]
    fn truncated_or_altered_files_are_detected() {
        let mut file = init_segment(&entry(), 640, 480);
        let a = [1u8; 100];
        file.extend_from_slice(&fragment(1, &[Sample { data: &a, time: 0, key: true }], 9000));
        assert!(inspect(&file).is_some());
        assert!(inspect(&file[..file.len() - 10]).is_none(), "truncated mdat");
        assert!(inspect(&file[40..]).is_none(), "missing header");
        assert!(inspect(b"").is_none());
    }

    #[test]
    fn index_finds_every_fragment_and_stops_at_a_cut() {
        let mut file = init_segment(&entry(), 640, 480);
        let init = file.len() as u64;
        let mut offsets = vec![];
        for n in 0..3u32 {
            offsets.push(file.len() as u64);
            let samples = [
                Sample { data: &[1; 100], time: (n as u64) * 90_000, key: true },
                Sample { data: &[2; 50], time: (n as u64) * 90_000 + 45_000, key: false },
            ];
            file.extend_from_slice(&fragment(n + 1, &samples, (n as u64 + 1) * 90_000));
        }
        let len = file.len() as u64;
        let idx = scan_index(&mut std::io::Cursor::new(&file), len).unwrap().unwrap();
        assert_eq!(idx.init_size, init);
        assert_eq!(idx.fragments.iter().map(|f| f.offset).collect::<Vec<_>>(), offsets);
        assert_eq!(idx.fragments[1].start, 1.0);
        assert_eq!(idx.fragments[2].end, 3.0);
        assert_eq!(idx.duration, 3.0);
        assert_eq!(idx.samples, 6);
        assert_eq!(idx.fragments.last().map(|f| f.offset + f.size), Some(len));

        // Cut inside the last fragment: the first two remain usable.
        let cut = &file[..file.len() - 10];
        let idx = scan_index(&mut std::io::Cursor::new(cut), cut.len() as u64).unwrap().unwrap();
        assert_eq!(idx.fragments.len(), 2);
        // Not one of our files.
        assert!(scan_index(&mut std::io::Cursor::new(b"garbage!"), 8).unwrap().is_none());
    }
}
