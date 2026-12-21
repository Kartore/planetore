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

/// Physical memory (`MemTotal` in Linux `/proc/meminfo`, `hw.memsize` on macOS), or `None` if
/// unavailable.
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
        let s = std::fs::read_to_string("/proc/meminfo").ok()?;
        let line = s.lines().find(|l| l.starts_with("MemTotal:"))?;
        let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
        Some(kb * 1024)
    }
}

/// Available memory (`MemAvailable` in Linux `/proc/meminfo`), or `None` if unavailable.
pub fn available_memory_bytes() -> Option<u64> {
    let s = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = s.lines().find(|l| l.starts_with("MemAvailable:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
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
}
