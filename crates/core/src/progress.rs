//! Periodic progress logging for long stages (reading and encoding a planet each take hours).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Progress unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    /// Item count.
    Count,
    /// Bytes (e.g. read position in a file).
    Bytes,
}

struct Stage {
    name: String,
    unit: Unit,
    start: Instant,
}

/// Current stage and its progress. Can be advanced from any thread.
pub struct Progress {
    stage: Mutex<Stage>,
    done: AtomicU64,
    total: AtomicU64,
}

impl Default for Progress {
    fn default() -> Self {
        Self::new()
    }
}

impl Progress {
    pub fn new() -> Self {
        Self {
            stage: Mutex::new(Stage {
                name: String::new(),
                unit: Unit::Count,
                start: Instant::now(),
            }),
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
        }
    }

    /// Starts a stage. `total` 0 means the total is unknown (only count and rate are shown).
    pub fn start(&self, name: impl Into<String>, total: u64, unit: Unit) {
        let mut s = self.stage.lock().unwrap();
        *s = Stage {
            name: name.into(),
            unit,
            start: Instant::now(),
        };
        self.done.store(0, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
    }

    pub fn add(&self, n: u64) {
        self.done.fetch_add(n, Ordering::Relaxed);
    }

    /// Sets progress to `done` (never goes backwards).
    pub fn set(&self, done: u64) {
        self.done.fetch_max(done, Ordering::Relaxed);
    }

    /// Current progress as one line, or `None` if no stage has started.
    pub fn line(&self) -> Option<String> {
        let s = self.stage.lock().unwrap();
        if s.name.is_empty() {
            return None;
        }
        let done = self.done.load(Ordering::Relaxed);
        let total = self.total.load(Ordering::Relaxed);
        let secs = s.start.elapsed().as_secs_f64();
        Some(format_line(&s.name, s.unit, done, total, secs))
    }

    /// While running `f`, logs progress (and `extra`'s string) every `interval`; 0 disables logging.
    pub fn report_while<R>(
        &self,
        interval: Duration,
        extra: impl Fn() -> String + Sync,
        f: impl FnOnce() -> R,
    ) -> R {
        if interval.is_zero() {
            return f();
        }
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let step = Duration::from_millis(100).min(interval);
                let mut next = Instant::now() + interval;
                while !stop.load(Ordering::Relaxed) {
                    std::thread::sleep(step);
                    if Instant::now() >= next {
                        next += interval;
                        if let Some(line) = self.line() {
                            log::info!("{line}{}", extra());
                        }
                    }
                }
            });
            let r = f();
            stop.store(true, Ordering::Relaxed);
            r
        })
    }
}

fn format_line(name: &str, unit: Unit, done: u64, total: u64, secs: f64) -> String {
    let amount = |v: f64| match unit {
        Unit::Count => human_count(v),
        Unit::Bytes => human_bytes(v),
    };
    if done == 0 && total == 0 {
        return name.to_string();
    }
    let rate = if secs > 0.0 { done as f64 / secs } else { 0.0 };
    let mut line = format!("{name}: {}", amount(done as f64));
    if total > 0 {
        let frac = (done as f64 / total as f64).min(1.0);
        line = format!(
            "{name}: {:.0}% ({} / {})",
            frac * 100.0,
            amount(done as f64),
            amount(total as f64)
        );
        if done > 0 && done < total && rate > 0.0 {
            let eta = (total - done) as f64 / rate;
            line += &format!(", {}/s, ETA {}", amount(rate), human_duration(eta));
            return line;
        }
    }
    if rate > 0.0 {
        line += &format!(", {}/s", amount(rate));
    }
    line
}

fn human_count(v: f64) -> String {
    if v >= 1e9 {
        format!("{:.2}G", v / 1e9)
    } else if v >= 1e6 {
        format!("{:.1}M", v / 1e6)
    } else if v >= 1e3 {
        format!("{:.1}k", v / 1e3)
    } else {
        format!("{v:.0}")
    }
}

pub fn human_bytes(v: f64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = v;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{v:.0} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

fn human_duration(secs: f64) -> String {
    let s = secs.round() as u64;
    if s >= 3600 {
        format!("{}h{:02}m", s / 3600, s % 3600 / 60)
    } else if s >= 60 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else {
        format!("{s}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_show_percent_rate_and_eta() {
        assert_eq!(
            format_line("encode", Unit::Count, 250_000, 1_000_000, 10.0),
            "encode: 25% (250.0k / 1.0M), 25.0k/s, ETA 30s"
        );
        assert_eq!(
            format_line("osm pass 2", Unit::Bytes, 1 << 30, 4 << 30, 60.0),
            "osm pass 2: 25% (1.0 GiB / 4.0 GiB), 17.1 MiB/s, ETA 3m00s"
        );
        // Unknown total: only amount and rate.
        assert_eq!(
            format_line("reading 'ne'", Unit::Count, 1500, 0, 3.0),
            "reading 'ne': 1.5k, 500/s"
        );
        // Sources of unknown size show only the name.
        assert_eq!(
            format_line("reading 'ne'", Unit::Count, 0, 0, 3.0),
            "reading 'ne'"
        );
        assert_eq!(human_duration(7300.0), "2h01m");
    }

    #[test]
    fn report_while_returns_the_result() {
        let p = Progress::new();
        p.start("x", 10, Unit::Count);
        p.add(3);
        p.set(2);
        assert!(p.line().unwrap().starts_with("x: 30% (3 / 10)"));
        let r = p.report_while(Duration::from_millis(1), String::new, || {
            std::thread::sleep(Duration::from_millis(20));
            42
        });
        assert_eq!(r, 42);
    }
}
