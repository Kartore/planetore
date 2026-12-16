//! Checks before reading whether the disks for temporary files and the output look large enough
//! (only warns).
//!
//! On a planet run, running out would only show up after hours of reading. The ratios come from
//! a measured run of the whole of Japan (2.8 GiB OSM PBF) with the OpenMapTiles schema: node
//! coordinate table 1.8 GiB (0.65x the PBF), sort records 7.0 GiB (2.5x the input), compressed
//! temporary files 3.1 GiB (1.1x), output 1.6 GiB (0.6x). Schemas with fewer layers need much
//! less. Non-PBF inputs (ocean polygons etc.) count as 0.3x, since features outside the bounds
//! are dropped and full-cover tiles do not go through the sort.

use std::path::Path;

/// Estimated sizes in bytes
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Estimate {
    pub tmp: u64,
    pub output: u64,
}

/// `pbf_bytes` is the total size of OSM PBFs, `other_bytes` that of the other sources.
/// `parts` is N of `--part K/N`: a part needs about 1/N of the sort and output space, but the
/// full node coordinate table. If the sort records fit in one chunk (`chunk_bytes`), the sort
/// uses no temporary files.
pub fn estimate(pbf_bytes: u64, other_bytes: u64, parts: u32, chunk_bytes: usize) -> Estimate {
    let parts = parts.max(1) as f64;
    let node_store = pbf_bytes as f64 * 0.65;
    let input_bytes = pbf_bytes as f64 + other_bytes as f64 * 0.3;
    let records = input_bytes * 2.5 / parts;
    let sort = if records <= chunk_bytes as f64 {
        0.0
    } else {
        input_bytes * 1.1 / parts
    };
    let output = input_bytes * 0.6 / parts;
    Estimate {
        tmp: (node_store + sort) as u64,
        output: output as u64,
    }
}

/// Free disk space, and which filesystem it is on (if temp and output share one, their needs
/// are added before comparing)
#[derive(Debug, Clone, Copy)]
pub struct Free {
    pub device: u64,
    pub bytes: u64,
}

/// Free space on the filesystem of `path` (walks up to the nearest existing ancestor)
#[cfg(unix)]
pub fn free_space(path: &Path) -> Option<Free> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    let mut dir = path;
    while !dir.exists() {
        dir = dir.parent()?;
        if dir.as_os_str().is_empty() {
            dir = Path::new(".");
        }
    }
    let device = std::fs::metadata(dir).ok()?.dev();
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: statvfs only writes into a zeroed struct
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some(Free {
        device,
        bytes: st.f_bavail as u64 * st.f_frsize as u64,
    })
}

#[cfg(not(unix))]
pub fn free_space(_path: &Path) -> Option<Free> {
    None
}

/// Returns warning messages if space looks insufficient
pub fn shortage(
    need: Estimate,
    tmp_dir: &Path,
    tmp: Free,
    output: &Path,
    out: Free,
) -> Vec<String> {
    let size = |b: u64| planetore_core::progress::human_bytes(b as f64);
    let mut warnings = Vec::new();
    if tmp.device == out.device {
        let total = need.tmp + need.output;
        if tmp.bytes < total {
            warnings.push(format!(
                "{} has {} free, but the temporary files and the output may need about {} \
                 ({} + {}); give --tmp-dir or the output on another disk if it runs out",
                tmp_dir.display(),
                size(tmp.bytes),
                size(total),
                size(need.tmp),
                size(need.output)
            ));
        }
        return warnings;
    }
    if tmp.bytes < need.tmp {
        warnings.push(format!(
            "{} has {} free, but the temporary files may need about {}; \
             give --tmp-dir on another disk if it runs out",
            tmp_dir.display(),
            size(tmp.bytes),
            size(need.tmp)
        ));
    }
    if out.bytes < need.output {
        warnings.push(format!(
            "the disk of {} has {} free, but the output may need about {}",
            output.display(),
            size(out.bytes),
            size(need.output)
        ));
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    #[test]
    fn estimates_follow_the_japan_run() {
        // Whole-Japan OMT: PBF 2.8 GiB, others 1.0 GiB -> temp 1.8 + 3.1, output 1.6 (measured)
        let g = |v: f64| (v * GIB as f64) as u64;
        let e = estimate(g(2.77), g(1.0), 1, 1 << 30);
        assert!((g(5.0)..g(5.5)).contains(&e.tmp), "{e:?}");
        assert!((g(1.6)..g(2.0)).contains(&e.output), "{e:?}");
        let e = estimate(2 * GIB, 3 * GIB, 1, 1 << 30);
        assert_eq!(e.output, (2.9 * 0.6 * GIB as f64) as u64);
        // A part needs 1/N of the sort and output, but the full node coordinate table
        let p = estimate(2 * GIB, 3 * GIB, 4, 1 << 30);
        assert!(p.tmp < e.tmp && p.tmp > (2.0 * 0.65 * GIB as f64) as u64);
        assert_eq!(p.output, e.output / 4);
        // If the sort fits in memory, temp space is just the node coordinate table
        let small = estimate(200 << 20, 100 << 20, 1, 1 << 30);
        assert_eq!(small.tmp, ((200 << 20) as f64 * 0.65) as u64);
    }

    #[test]
    fn warns_only_when_short() {
        let need = Estimate {
            tmp: 10 * GIB,
            output: 4 * GIB,
        };
        let (t, o) = (Path::new("/tmp"), Path::new("out.pmtiles"));
        let free = |device, bytes| Free { device, bytes };
        // Same disk: compare the sum
        assert!(shortage(need, t, free(1, 20 * GIB), o, free(1, 20 * GIB)).is_empty());
        let w = shortage(need, t, free(1, 12 * GIB), o, free(1, 12 * GIB));
        assert_eq!(w.len(), 1);
        assert!(
            w[0].contains("about 14.0 GiB (10.0 GiB + 4.0 GiB)"),
            "{w:?}"
        );
        // Different disks: compare each
        assert!(shortage(need, t, free(1, 12 * GIB), o, free(2, 5 * GIB)).is_empty());
        let w = shortage(need, t, free(1, 9 * GIB), o, free(2, 3 * GIB));
        assert_eq!(w.len(), 2, "{w:?}");
        assert!(w[0].contains("--tmp-dir"), "{w:?}");
        assert!(w[1].contains("out.pmtiles"), "{w:?}");
    }

    #[cfg(unix)]
    #[test]
    fn free_space_of_a_path_that_does_not_exist_yet() {
        let dir = tempfile::tempdir().unwrap();
        let a = free_space(dir.path()).unwrap();
        let b = free_space(&dir.path().join("no/such/dir/out.pmtiles")).unwrap();
        assert_eq!(a.device, b.device);
        assert!(free_space(Path::new("relative-out.pmtiles")).is_some());
    }
}
