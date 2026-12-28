//! Runtime measurements.

/// Peak RSS (`VmHWM` in Linux `/proc/self/status`), or `None` if unavailable.
pub fn peak_rss_bytes() -> Option<u64> {
    let s = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = s.lines().find(|l| l.starts_with("VmHWM:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
}

/// CPU time (user and system) of the whole process so far, or `None` if unavailable.
pub fn process_cpu_time() -> Option<std::time::Duration> {
    #[cfg(unix)]
    {
        // SAFETY: getrusage only writes the struct passed to it.
        let mut u: libc::rusage = unsafe { std::mem::zeroed() };
        if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut u) } != 0 {
            return None;
        }
        let tv = |t: libc::timeval| {
            std::time::Duration::from_secs(t.tv_sec as u64)
                + std::time::Duration::from_micros(t.tv_usec as u64)
        };
        Some(tv(u.ru_utime) + tv(u.ru_stime))
    }
    #[cfg(not(unix))]
    None
}

/// Physical memory (`MemTotal` in Linux `/proc/meminfo`, `hw.memsize` on macOS), capped by the
/// cgroup memory limit when running in a container, or `None` if unavailable.
pub fn total_memory_bytes() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        let mut size: u64 = 0;
        let mut len = std::mem::size_of::<u64>();
        // SAFETY: sysctlbyname writes at most `len` bytes to `size`.
        let r = unsafe {
            libc::sysctlbyname(
                c"hw.memsize".as_ptr(),
                (&mut size as *mut u64).cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        (r == 0 && size > 0).then_some(size)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let host = meminfo_bytes("MemTotal:");
        combine_total(host, cgroup_memory().map(|(limit, _)| limit))
    }
}

/// Available memory (`MemAvailable` in Linux `/proc/meminfo`), capped by the memory left in the
/// cgroup when running in a container, or `None` if unavailable.
pub fn available_memory_bytes() -> Option<u64> {
    let host = meminfo_bytes("MemAvailable:");
    let cgroup = cgroup_memory();
    combine_available(host, cgroup.map(|(l, _)| l), cgroup.map(|(_, u)| u))
}

/// A value in bytes from `/proc/meminfo` (`key` includes the colon, e.g. `MemTotal:`).
fn meminfo_bytes(key: &str) -> Option<u64> {
    let s = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = s.lines().find(|l| l.starts_with(key))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
}

/// Memory limit (bytes) and current usage (bytes) of the cgroup this process belongs to, from
/// cgroup v2 (`memory.max` / `memory.current`) or v1 (`memory.limit_in_bytes` /
/// `memory.usage_in_bytes`). `None` if there is no finite cgroup limit (including when the limit
/// is `max` or the v1 "unlimited" sentinel).
pub fn cgroup_memory() -> Option<(u64, u64)> {
    #[cfg(target_os = "linux")]
    {
        use std::path::PathBuf;
        let (v2_path, v1_path, _) = proc_cgroup_paths();
        let mut candidates: Vec<(PathBuf, &str, &str)> = Vec::new();
        if let Some(path) = &v2_path {
            candidates.push((
                cgroup_join("/sys/fs/cgroup", path, "memory.max"),
                "memory.max",
                "memory.current",
            ));
        }
        candidates.push((
            PathBuf::from("/sys/fs/cgroup/memory.max"),
            "memory.max",
            "memory.current",
        ));
        if let Some(path) = &v1_path {
            candidates.push((
                cgroup_join("/sys/fs/cgroup/memory", path, "memory.limit_in_bytes"),
                "memory.limit_in_bytes",
                "memory.usage_in_bytes",
            ));
        }
        candidates.push((
            PathBuf::from("/sys/fs/cgroup/memory/memory.limit_in_bytes"),
            "memory.limit_in_bytes",
            "memory.usage_in_bytes",
        ));
        for (limit_path, _limit_name, usage_name) in candidates {
            let Some(text) = std::fs::read_to_string(&limit_path).ok() else {
                continue;
            };
            let Some(limit) = parse_cgroup_limit(&text) else {
                continue;
            };
            let usage = limit_path
                .parent()
                .and_then(|dir| std::fs::read_to_string(dir.join(usage_name)).ok())
                .and_then(|t| t.trim().parse::<u64>().ok())
                .unwrap_or(0);
            return Some((limit, usage));
        }
        None
    }
    #[cfg(not(target_os = "linux"))]
    None
}

/// The cgroup v2 path, v1 memory path and v1 cpu path of this process from `/proc/self/cgroup`.
#[cfg(target_os = "linux")]
fn proc_cgroup_paths() -> (Option<String>, Option<String>, Option<String>) {
    let proc_cgroup = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    let (mut v2, mut v1_memory, mut v1_cpu) = (None, None, None);
    for line in proc_cgroup.lines() {
        let mut parts = line.splitn(3, ':');
        let (Some(_id), Some(controllers), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if controllers.is_empty() && line.starts_with("0::") {
            v2 = Some(path.trim().to_string());
            continue;
        }
        for c in controllers.split(',') {
            if c == "memory" {
                v1_memory = Some(path.trim().to_string());
            }
            if c == "cpu" {
                v1_cpu = Some(path.trim().to_string());
            }
        }
    }
    (v2, v1_memory, v1_cpu)
}

#[cfg(target_os = "linux")]
fn cgroup_join(base: &str, path: &str, file: &str) -> std::path::PathBuf {
    let path = path.trim_start_matches('/');
    if path.is_empty() {
        std::path::PathBuf::from(base).join(file)
    } else {
        std::path::PathBuf::from(base).join(path).join(file)
    }
}

/// CPU limit (in whole CPUs, rounded up) of the cgroup this process belongs to, from cgroup v2
/// (`cpu.max`) or v1 (`cpu.cfs_quota_us` / `cpu.cfs_period_us`). `None` if there is no finite
/// quota.
pub fn cgroup_cpu_quota() -> Option<usize> {
    #[cfg(target_os = "linux")]
    {
        use std::path::PathBuf;
        let (v2_path, _, v1_cpu_path) = proc_cgroup_paths();
        let mut v2_candidates: Vec<PathBuf> = Vec::new();
        if let Some(path) = &v2_path {
            v2_candidates.push(cgroup_join("/sys/fs/cgroup", path, "cpu.max"));
        }
        v2_candidates.push(PathBuf::from("/sys/fs/cgroup/cpu.max"));
        for p in v2_candidates {
            if let Ok(text) = std::fs::read_to_string(&p)
                && let Some(n) = parse_cpu_max(&text)
            {
                return Some(n);
            }
        }
        let mut v1_dirs: Vec<PathBuf> = Vec::new();
        if let Some(path) = &v1_cpu_path {
            let path = path.trim_start_matches('/');
            if path.is_empty() {
                v1_dirs.push(PathBuf::from("/sys/fs/cgroup/cpu"));
            } else {
                v1_dirs.push(PathBuf::from("/sys/fs/cgroup/cpu").join(path));
            }
        }
        v1_dirs.push(PathBuf::from("/sys/fs/cgroup/cpu"));
        for dir in v1_dirs {
            let Some(quota) = std::fs::read_to_string(dir.join("cpu.cfs_quota_us"))
                .ok()
                .and_then(|t| t.trim().parse::<i64>().ok())
            else {
                continue;
            };
            if quota <= 0 {
                continue;
            }
            let period = std::fs::read_to_string(dir.join("cpu.cfs_period_us"))
                .ok()
                .and_then(|t| t.trim().parse::<u64>().ok())
                .unwrap_or(100_000);
            if period == 0 {
                continue;
            }
            return Some((quota as u64).div_ceil(period).max(1) as usize);
        }
        None
    }
    #[cfg(not(target_os = "linux"))]
    None
}

/// Effective CPU count for this process: available CPUs capped by the cgroup CPU quota.
pub fn effective_cpus() -> usize {
    let host = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    match cgroup_cpu_quota() {
        Some(quota) => host.min(quota).max(1),
        None => host,
    }
}

/// Parses cgroup v2 `cpu.max` (`QUOTA PERIOD` or `max PERIOD`) into whole CPUs.
fn parse_cpu_max(text: &str) -> Option<usize> {
    let mut it = text.split_whitespace();
    let quota = it.next()?;
    if quota == "max" {
        return None;
    }
    let quota: u64 = quota.parse().ok()?;
    let period: u64 = it.next().and_then(|p| p.parse().ok()).unwrap_or(100_000);
    if quota == 0 || period == 0 {
        return None;
    }
    Some(quota.div_ceil(period).max(1) as usize)
}

/// Parses a cgroup memory limit file. `max` and the very large v1 "unlimited" sentinel mean no
/// limit.
fn parse_cgroup_limit(text: &str) -> Option<u64> {
    let text = text.trim();
    if text.is_empty() || text == "max" {
        return None;
    }
    let v: u64 = text.parse().ok()?;
    (v < (1u64 << 60)).then_some(v)
}

fn combine_total(host: Option<u64>, limit: Option<u64>) -> Option<u64> {
    match (host, limit) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

fn combine_available(host: Option<u64>, limit: Option<u64>, usage: Option<u64>) -> Option<u64> {
    let cgroup = match (limit, usage) {
        (Some(limit), Some(usage)) => Some(limit.saturating_sub(usage)),
        (Some(limit), None) => Some(limit),
        _ => None,
    };
    match (host, cgroup) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// Bytes of the live [`CacheReservation`]s.
static CACHE_RESERVED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Marks a file read at random (the node store) as needed in the page cache while this lives. The
/// page cache counts as available memory, so memory budgets that go by the available memory
/// subtract these bytes ([`cache_reserved_bytes`]): taking them would send the reads to disk.
#[derive(Debug)]
pub struct CacheReservation(u64);

impl CacheReservation {
    pub fn new(bytes: u64) -> Self {
        CACHE_RESERVED.fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
        Self(bytes)
    }
}

impl Drop for CacheReservation {
    fn drop(&mut self) {
        CACHE_RESERVED.fetch_sub(self.0, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Bytes of page cache reserved by live [`CacheReservation`]s.
pub fn cache_reserved_bytes() -> u64 {
    CACHE_RESERVED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Drops the first `len` bytes of `file` (all of it for 0) from the page cache, writing them back
/// first if `write_back`. For files read or written once that would otherwise push out files read
/// at random (the node store). Linux only; failures change nothing.
pub fn drop_page_cache(file: &std::fs::File, len: u64, write_back: bool) {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        if write_back && file.sync_data().is_err() {
            return;
        }
        // SAFETY: advice on an open file descriptor; no memory is touched.
        unsafe {
            libc::posix_fadvise(
                file.as_raw_fd(),
                0,
                len as libc::off_t,
                libc::POSIX_FADV_DONTNEED,
            );
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (file, len, write_back);
}

/// Current RSS (`VmRSS` in Linux `/proc/self/status`), or `None` if unavailable.
pub fn current_rss_bytes() -> Option<u64> {
    let s = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = s.lines().find(|l| l.starts_with("VmRSS:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
}

/// Time-weighted averages of counts that change over time (where work waits, for finding what
/// holds it up).
pub struct Occupancy<const N: usize> {
    start: std::time::Instant,
    last: std::time::Instant,
    counts: [usize; N],
    /// Block-seconds per count.
    sums: [f64; N],
}

impl<const N: usize> Occupancy<N> {
    pub fn new() -> Self {
        let now = std::time::Instant::now();
        Self {
            start: now,
            last: now,
            counts: [0; N],
            sums: [0.0; N],
        }
    }

    /// The counts from now on.
    pub fn set(&mut self, counts: [usize; N]) {
        let now = std::time::Instant::now();
        let dt = now.duration_since(self.last).as_secs_f64();
        for (sum, &c) in self.sums.iter_mut().zip(&self.counts) {
            *sum += c as f64 * dt;
        }
        (self.counts, self.last) = (counts, now);
    }

    pub fn averages(&self) -> [f64; N] {
        let wall = self.last.duration_since(self.start).as_secs_f64().max(1e-9);
        self.sums.map(|s| s / wall)
    }
}

impl<const N: usize> Default for Occupancy<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each count weighs by how long it held.
    #[test]
    fn occupancy_averages_over_time() {
        let mut o = Occupancy::<2>::new();
        o.set([10, 4]);
        std::thread::sleep(std::time::Duration::from_millis(30));
        o.set([0, 4]);
        std::thread::sleep(std::time::Duration::from_millis(30));
        o.set([0, 0]);
        let [a, b] = o.averages();
        assert!((2.0..8.0).contains(&a), "{a}");
        assert!((3.9..=4.0).contains(&b), "{b}");
    }

    #[test]
    fn cache_reservations_add_up_while_they_live() {
        // No other test in this crate reserves page cache.
        let before = cache_reserved_bytes();
        let a = CacheReservation::new(5 << 20);
        {
            let _b = CacheReservation::new(3 << 20);
            assert_eq!(cache_reserved_bytes(), before + (8 << 20));
        }
        assert_eq!(cache_reserved_bytes(), before + (5 << 20));
        drop(a);
        assert_eq!(cache_reserved_bytes(), before);
    }

    #[test]
    fn cgroup_memory_limits_cap_host_memory() {
        assert_eq!(parse_cgroup_limit("max\n"), None);
        assert_eq!(parse_cgroup_limit(""), None);
        // cgroup v1 "unlimited"
        assert_eq!(parse_cgroup_limit("9223372036854771712"), None);
        assert_eq!(parse_cgroup_limit("1073741824\n"), Some(1 << 30));
        assert_eq!(parse_cgroup_limit("not a number"), None);
        assert_eq!(parse_cpu_max("max 100000\n"), None);
        assert_eq!(parse_cpu_max("200000 100000\n"), Some(2));
        // Fractional quotas round up to a usable thread count.
        assert_eq!(parse_cpu_max("150000 100000\n"), Some(2));
        assert_eq!(parse_cpu_max("50000 100000\n"), Some(1));
        assert_eq!(parse_cpu_max("0 100000\n"), None);

        let gib = 1u64 << 30;
        // Container limit below host total.
        assert_eq!(combine_total(Some(64 * gib), Some(8 * gib)), Some(8 * gib));
        // Host smaller than the cgroup limit (or no cgroup).
        assert_eq!(combine_total(Some(4 * gib), Some(8 * gib)), Some(4 * gib));
        assert_eq!(combine_total(Some(4 * gib), None), Some(4 * gib));
        assert_eq!(combine_total(None, Some(8 * gib)), Some(8 * gib));
        assert_eq!(combine_total(None, None), None);

        // Available memory: min(host available, limit - usage).
        assert_eq!(
            combine_available(Some(32 * gib), Some(8 * gib), Some(6 * gib)),
            Some(2 * gib)
        );
        assert_eq!(
            combine_available(Some(2 * gib), Some(8 * gib), Some(6 * gib)),
            Some(2 * gib)
        );
        // Usage above the limit saturates at zero rather than underflowing.
        assert_eq!(
            combine_available(Some(32 * gib), Some(8 * gib), Some(9 * gib)),
            Some(0)
        );
        assert_eq!(
            combine_available(Some(32 * gib), None, None),
            Some(32 * gib)
        );
        assert_eq!(
            combine_available(None, Some(8 * gib), Some(gib)),
            Some(7 * gib)
        );
    }
}
