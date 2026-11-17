//! Host resource measurements (Windows): CPU, memory and disk space.
//!
//! Values are measured, never estimated. On other platforms the functions
//! return `None` so that callers show "not available" instead of zeros.

use std::path::Path;
use std::sync::Mutex;

use serde::Serialize;

#[derive(Debug, Clone, Copy, Serialize, Default)]
pub struct Memory {
    pub total_bytes: u64,
    pub available_bytes: u64,
    /// Working set of this process.
    pub process_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DiskSpace {
    pub total_bytes: u64,
    pub free_bytes: u64,
}

#[derive(Debug, Clone, Copy)]
struct CpuSample {
    idle: u64,
    total: u64,
}

static LAST_CPU: Mutex<Option<CpuSample>> = Mutex::new(None);

#[cfg(windows)]
fn filetime(ft: windows::Win32::Foundation::FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
}

#[cfg(windows)]
fn cpu_sample() -> Option<CpuSample> {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::GetSystemTimes;
    let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
    // SAFETY: all three pointers refer to live, writable FILETIME values.
    unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).ok()? };
    // Kernel time includes idle time.
    Some(CpuSample { idle: filetime(idle), total: filetime(kernel) + filetime(user) })
}

#[cfg(not(windows))]
fn cpu_sample() -> Option<CpuSample> {
    None
}

/// System-wide CPU utilisation in percent since the previous call.
/// Returns `None` on the first call (no interval yet) or when unavailable.
pub fn cpu_percent() -> Option<f32> {
    let now = cpu_sample()?;
    let mut last = LAST_CPU.lock().unwrap_or_else(|e| e.into_inner());
    let previous = last.replace(now)?;
    let total = now.total.checked_sub(previous.total)?;
    let idle = now.idle.checked_sub(previous.idle)?;
    if total == 0 {
        return None;
    }
    Some(((total.saturating_sub(idle)) as f32 / total as f32 * 100.0).clamp(0.0, 100.0))
}

#[cfg(windows)]
pub fn memory() -> Option<Memory> {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows::Win32::System::Threading::GetCurrentProcess;

    let mut status = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: `status` is a properly sized, writable MEMORYSTATUSEX.
    unsafe { GlobalMemoryStatusEx(&mut status).ok()? };
    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    // SAFETY: `counters` is writable and `size` is its exact size; the
    // pseudo-handle from GetCurrentProcess needs no closing.
    let process_bytes = unsafe {
        match GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) {
            Ok(()) => counters.WorkingSetSize as u64,
            Err(_) => 0,
        }
    };
    Some(Memory { total_bytes: status.ullTotalPhys, available_bytes: status.ullAvailPhys, process_bytes })
}

#[cfg(not(windows))]
pub fn memory() -> Option<Memory> {
    None
}

/// Free and total space of the volume containing `path`.
#[cfg(windows)]
pub fn disk_space(path: &Path) -> Option<DiskSpace> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let (mut free_to_caller, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: `wide` is NUL-terminated and outlives the call; the output
    // pointers refer to live u64 values.
    unsafe {
        GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut free_to_caller), Some(&mut total), Some(&mut free))
            .ok()?;
    }
    Some(DiskSpace { total_bytes: total, free_bytes: free_to_caller })
}

#[cfg(not(windows))]
pub fn disk_space(_path: &Path) -> Option<DiskSpace> {
    None
}

/// Longest wait for [`disk_space_async`]; a network share that is down can
/// otherwise block for the SMB time-out (tens of seconds).
const DISK_SPACE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// After a time-out the path is reported unavailable without asking again
/// for this long, so an outage does not pile up blocked threads.
const DISK_SPACE_COOL_OFF: std::time::Duration = std::time::Duration::from_secs(30);

static SLOW_PATHS: std::sync::Mutex<Option<std::collections::HashMap<std::path::PathBuf, std::time::Instant>>> =
    std::sync::Mutex::new(None);

/// What a free-space check found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpaceCheck {
    Known(DiskSpace),
    /// The volume answered that it is not there (missing drive, bad path).
    Unavailable,
    /// The volume did not answer in time (or timed out recently). Not
    /// proof that it is gone: a busy NAS can be slow for a moment, and
    /// recording to it must not stop for that.
    Slow,
}

impl SpaceCheck {
    pub fn known(self) -> Option<DiskSpace> {
        match self {
            SpaceCheck::Known(s) => Some(s),
            _ => None,
        }
    }
}

/// [`disk_space`] off the async threads, with a time limit.
pub async fn disk_space_checked(path: &Path) -> SpaceCheck {
    let key = path.to_path_buf();
    {
        let slow = SLOW_PATHS.lock().unwrap_or_else(|e| e.into_inner());
        if slow.as_ref().and_then(|m| m.get(&key)).is_some_and(|t| t.elapsed() < DISK_SPACE_COOL_OFF) {
            return SpaceCheck::Slow;
        }
    }
    let p = key.clone();
    match tokio::time::timeout(DISK_SPACE_TIMEOUT, tokio::task::spawn_blocking(move || disk_space(&p))).await {
        Ok(Ok(space)) => {
            if let Some(m) = SLOW_PATHS.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                m.remove(&key);
            }
            space.map_or(SpaceCheck::Unavailable, SpaceCheck::Known)
        }
        Ok(Err(_)) => SpaceCheck::Unavailable,
        Err(_) => {
            tracing::warn!(path = %key.display(), "the storage volume did not answer in time");
            SLOW_PATHS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_or_insert_with(Default::default)
                .insert(key, std::time::Instant::now());
            SpaceCheck::Slow
        }
    }
}

/// Free space for display: `None` when unavailable or not answering.
pub async fn disk_space_async(path: &Path) -> Option<DiskSpace> {
    disk_space_checked(path).await.known()
}

pub fn logical_cpus() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
}

#[cfg(all(test, windows))]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn memory_is_plausible() {
        let m = memory().unwrap();
        assert!(m.total_bytes > 256 * 1024 * 1024);
        assert!(m.available_bytes <= m.total_bytes);
        assert!(m.process_bytes > 0 && m.process_bytes < m.total_bytes);
    }

    #[test]
    fn disk_space_of_temp_dir() {
        let d = disk_space(&std::env::temp_dir()).unwrap();
        assert!(d.total_bytes > 0 && d.free_bytes <= d.total_bytes);
        assert!(disk_space(Path::new("Q:\\definitely\\missing\\volume")).is_none());
    }

    /// Marks `path` as having timed out just now (tests).
    pub(crate) fn mark_slow(path: &Path) {
        SLOW_PATHS
            .lock()
            .unwrap()
            .get_or_insert_with(Default::default)
            .insert(path.to_path_buf(), std::time::Instant::now());
    }

    #[tokio::test]
    async fn slow_missing_and_known_volumes_are_told_apart() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(disk_space_checked(dir.path()).await, SpaceCheck::Known(_)));
        assert_eq!(disk_space_checked(Path::new("Q:\\definitely\\missing\\volume")).await, SpaceCheck::Unavailable);
        mark_slow(dir.path());
        assert_eq!(disk_space_checked(dir.path()).await, SpaceCheck::Slow, "no new call during the cool-off");
        assert!(disk_space_async(dir.path()).await.is_none(), "shown as unavailable");
    }

    #[test]
    fn cpu_needs_two_samples() {
        let _ = cpu_percent();
        std::thread::sleep(std::time::Duration::from_millis(120));
        let p = cpu_percent();
        if let Some(p) = p {
            assert!((0.0..=100.0).contains(&p));
        }
        assert!(logical_cpus() >= 1);
    }
}
