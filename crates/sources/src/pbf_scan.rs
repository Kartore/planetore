//! Quickly computes the coordinate bounds of PBF node blobs (for PBFs without a header bbox).
//!
//! osmpbf builds the whole PrimitiveBlock per blob (string table, tags, ID columns), which costs
//! about twice the decompression time. Here the protobuf is walked by hand reading only lat/lon
//! columns (all of Japan, 41,450 blobs: 5.9 s -> 3.1 s; the rest is mostly zlib). Only zlib and
//! uncompressed blobs are read; other compressions (zstd, lzma, ...) and malformed blobs return
//! `None` so the caller re-reads with osmpbf and reports the error.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

/// Maximum blob header size (spec: under 64 KiB).
const MAX_HEADER: usize = 64 * 1024;
/// Maximum blob size (spec: 32 MiB, with some headroom).
const MAX_BLOB: usize = 64 * 1024 * 1024;

/// `[west, south, east, north]` in nanodegrees.
pub(crate) type NanoBounds = [i64; 4];

/// Reusable buffers.
#[derive(Default)]
pub(crate) struct Buffers {
    header: Vec<u8>,
    blob: Vec<u8>,
    data: Vec<u8>,
}

/// Node bounds of the blob at `offset` (the position of the blob header length). `Some(None)` if the
/// blob has no nodes, `None` if it cannot be parsed.
pub(crate) fn node_bounds(
    file: &mut File,
    offset: u64,
    buf: &mut Buffers,
) -> Option<Option<NanoBounds>> {
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut len = [0u8; 4];
    file.read_exact(&mut len).ok()?;
    let len = u32::from_be_bytes(len) as usize;
    if len > MAX_HEADER {
        return None;
    }
    buf.header.resize(len, 0);
    file.read_exact(&mut buf.header).ok()?;
    let mut size = None;
    fields(&buf.header, |n, v| {
        if let (3, Val::Int(s)) = (n, v) {
            size = Some(s as usize);
        }
    })?;
    let size = size.filter(|&s| s <= MAX_BLOB)?;
    buf.blob.resize(size, 0);
    file.read_exact(&mut buf.blob).ok()?;

    let (mut raw, mut raw_size, mut zlib, mut other) = (None, None, None, false);
    fields(&buf.blob, |n, v| match (n, v) {
        (1, Val::Bytes(b)) => raw = Some(b),
        (2, Val::Int(s)) => raw_size = Some(s as usize),
        (3, Val::Bytes(b)) => zlib = Some(b),
        // lzma, bzip2, lz4, zstd
        (4..=7, _) => other = true,
        _ => {}
    })?;
    if other {
        return None;
    }
    let data: &[u8] = match (raw, zlib) {
        (Some(r), None) => r,
        (None, Some(z)) => {
            let n = raw_size.filter(|&n| n <= MAX_BLOB)?;
            buf.data.clear();
            buf.data.resize(n, 0);
            let mut d = flate2::Decompress::new(true);
            let status = d
                .decompress(z, &mut buf.data, flate2::FlushDecompress::Finish)
                .ok()?;
            if status != flate2::Status::StreamEnd || d.total_out() as usize != n {
                return None;
            }
            &buf.data
        }
        _ => return None,
    };
    block_bounds(data)
}

/// What a blob header starts with when the type ("OSMData") is its first field.
const DATA_HEADER: &[u8] = b"\x0a\x07OSMData";

/// Type and data size of the blob whose header length is at `pos`, and where the next blob starts;
/// `None` unless it parses and fits in the file.
fn blob_at(file: &mut File, len: u64, pos: u64, buf: &mut Vec<u8>) -> Option<(bool, u64)> {
    file.seek(SeekFrom::Start(pos)).ok()?;
    let mut n = [0u8; 4];
    file.read_exact(&mut n).ok()?;
    let n = u32::from_be_bytes(n) as usize;
    if n > MAX_HEADER {
        return None;
    }
    buf.resize(n, 0);
    file.read_exact(buf).ok()?;
    let (mut kind, mut size) = (None, None);
    fields(buf, |f, v| match (f, v) {
        (1, Val::Bytes(t)) => kind = Some(t == b"OSMData"),
        (3, Val::Int(s)) => size = Some(s),
        _ => {}
    })?;
    let size = size.filter(|&s| s <= MAX_BLOB as u64)?;
    let next = pos + 4 + n as u64 + size;
    (next <= len).then_some((kind?, next))
}

/// Start of the first data blob that starts in `[pos, end)`, found without reading the headers
/// before it: by looking for a header ([`DATA_HEADER`] right after the length) whose blob is
/// followed by another blob header or the end of the file. Assumes the type is the header's first
/// field (the caller checks this on the first blob).
pub(crate) fn data_blob_from(
    file: &mut File,
    len: u64,
    pos: u64,
    end: u64,
) -> std::io::Result<Option<u64>> {
    const WINDOW: usize = 256 << 10;
    let overlap = (DATA_HEADER.len() + 4) as u64;
    let (mut window, mut header) = (Vec::with_capacity(WINDOW), Vec::new());
    let mut at = pos;
    while at < end {
        // Candidates start in [at, at + WINDOW); read their first bytes too.
        let want = (WINDOW as u64 + overlap).min(len - at) as usize;
        window.resize(want, 0);
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut window)?;
        let mut from = 0;
        while let Some(i) = window[from..]
            .windows(DATA_HEADER.len())
            .position(|w| w == DATA_HEADER)
        {
            let hit = from + i;
            from = hit + 1;
            let Some(start) = (at + hit as u64).checked_sub(4).filter(|&s| s >= pos) else {
                continue;
            };
            if start >= end {
                return Ok(None);
            }
            let Some((true, next)) = blob_at(file, len, start, &mut header) else {
                continue;
            };
            if next == len || blob_at(file, len, next, &mut header).is_some() {
                return Ok(Some(start));
            }
        }
        at += WINDOW as u64;
    }
    Ok(None)
}

/// Bounds of the nodes (dense and plain) in a PrimitiveBlock.
fn block_bounds(block: &[u8]) -> Option<Option<NanoBounds>> {
    let (mut granularity, mut lat_offset, mut lon_offset) = (100i64, 0i64, 0i64);
    let mut groups = Vec::new();
    fields(block, |n, v| match (n, v) {
        (2, Val::Bytes(g)) => groups.push(g),
        (17, Val::Int(g)) => granularity = g as i32 as i64,
        (19, Val::Int(o)) => lat_offset = o as i64,
        (20, Val::Int(o)) => lon_offset = o as i64,
        _ => {}
    })?;
    // Collect bounds of the delta-decoded values (in granularity units); convert to nanodegrees at
    // the end.
    let mut r = [i64::MAX, i64::MAX, i64::MIN, i64::MIN];
    let mut add = |lat: i64, lon: i64| {
        r = [r[0].min(lon), r[1].min(lat), r[2].max(lon), r[3].max(lat)];
    };
    for g in groups {
        let mut ok = true;
        fields(g, |n, v| match (n, v) {
            // Plain nodes
            (1, Val::Bytes(node)) => {
                let (mut lat, mut lon) = (None, None);
                ok &= fields(node, |n, v| match (n, v) {
                    (8, Val::Int(x)) => lat = Some(unzigzag(x)),
                    (9, Val::Int(x)) => lon = Some(unzigzag(x)),
                    _ => {}
                })
                .is_some();
                match (lat, lon) {
                    (Some(lat), Some(lon)) => add(lat, lon),
                    _ => ok = false,
                }
            }
            // Dense nodes (lat/lon are delta-encoded packed sint64)
            (2, Val::Bytes(dense)) => {
                let (mut lats, mut lons): (&[u8], &[u8]) = (&[], &[]);
                ok &= fields(dense, |n, v| match (n, v) {
                    (8, Val::Bytes(b)) => lats = b,
                    (9, Val::Bytes(b)) => lons = b,
                    _ => {}
                })
                .is_some();
                let (mut i, mut j, mut lat, mut lon) = (0, 0, 0i64, 0i64);
                while i < lats.len() {
                    let (Some(a), Some(b)) = (varint(lats, &mut i), varint(lons, &mut j)) else {
                        ok = false;
                        break;
                    };
                    lat = lat.wrapping_add(unzigzag(a));
                    lon = lon.wrapping_add(unzigzag(b));
                    add(lat, lon);
                }
                ok &= j == lons.len();
            }
            _ => {}
        })?;
        if !ok {
            return None;
        }
    }
    if r[0] > r[2] {
        return Some(None);
    }
    // offset + granularity × value as in osmpbf (monotonic, so only the extremes need converting).
    let nano = |off: i64, v: i64| off.checked_add(granularity.checked_mul(v)?);
    let (w, s, e, n) = if granularity >= 0 {
        (r[0], r[1], r[2], r[3])
    } else {
        (r[2], r[3], r[0], r[1])
    };
    Some(Some([
        nano(lon_offset, w)?,
        nano(lat_offset, s)?,
        nano(lon_offset, e)?,
        nano(lat_offset, n)?,
    ]))
}

/// Converts nanodegree bounds to degrees (same computation as osmpbf's `lat()` / `lon()`).
pub(crate) fn to_degrees(b: NanoBounds) -> [f64; 4] {
    b.map(|v| 1e-9 * v as f64)
}

enum Val<'a> {
    Int(u64),
    Bytes(&'a [u8]),
}

fn varint(b: &[u8], i: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let x = *b.get(*i)?;
        *i += 1;
        v |= u64::from(x & 0x7f) << shift;
        if x < 0x80 {
            return Some(v);
        }
    }
    None
}

fn unzigzag(v: u64) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

/// Passes each protobuf field to `f(number, value)` in order. None if malformed.
fn fields<'a>(b: &'a [u8], mut f: impl FnMut(u64, Val<'a>)) -> Option<()> {
    let mut i = 0;
    while i < b.len() {
        let key = varint(b, &mut i)?;
        match key & 7 {
            0 => f(key >> 3, Val::Int(varint(b, &mut i)?)),
            1 => i = i.checked_add(8)?,
            2 => {
                let len = usize::try_from(varint(b, &mut i)?).ok()?;
                let end = i.checked_add(len).filter(|&e| e <= b.len())?;
                f(key >> 3, Val::Bytes(&b[i..end]));
                i = end;
            }
            5 => i = i.checked_add(4)?,
            _ => return None,
        }
    }
    (i == b.len()).then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put_varint(out: &mut Vec<u8>, mut v: u64) {
        while v >= 0x80 {
            out.push((v as u8) | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }
    fn put_bytes(out: &mut Vec<u8>, n: u64, b: &[u8]) {
        put_varint(out, n << 3 | 2);
        put_varint(out, b.len() as u64);
        out.extend_from_slice(b);
    }
    fn put_int(out: &mut Vec<u8>, n: u64, v: u64) {
        put_varint(out, n << 3);
        put_varint(out, v);
    }
    fn zz(v: i64) -> u64 {
        ((v << 1) ^ (v >> 63)) as u64
    }

    /// Block with dense nodes (delta-encoded) and plain nodes.
    fn block(dense: &[(i64, i64)], plain: &[(i64, i64)], gran: Option<u64>) -> Vec<u8> {
        let mut g = Vec::new();
        if !dense.is_empty() {
            let (mut lats, mut lons, mut ids) = (Vec::new(), Vec::new(), Vec::new());
            let (mut pl, mut po) = (0, 0);
            for &(lat, lon) in dense {
                put_varint(&mut ids, zz(1));
                put_varint(&mut lats, zz(lat - pl));
                put_varint(&mut lons, zz(lon - po));
                (pl, po) = (lat, lon);
            }
            let mut d = Vec::new();
            put_bytes(&mut d, 1, &ids);
            put_bytes(&mut d, 8, &lats);
            put_bytes(&mut d, 9, &lons);
            put_bytes(&mut g, 2, &d);
        }
        for &(lat, lon) in plain {
            let mut n = Vec::new();
            put_int(&mut n, 1, zz(7));
            put_int(&mut n, 8, zz(lat));
            put_int(&mut n, 9, zz(lon));
            put_bytes(&mut g, 1, &n);
        }
        let mut b = Vec::new();
        put_bytes(&mut b, 1, &[]);
        put_bytes(&mut b, 2, &g);
        if let Some(gr) = gran {
            put_int(&mut b, 17, gr);
        }
        b
    }

    fn file_with_blob(blob: &[u8]) -> (tempfile::NamedTempFile, File) {
        let mut header = Vec::new();
        put_bytes(&mut header, 1, b"OSMData");
        put_int(&mut header, 3, blob.len() as u64);
        let mut out = (header.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(&header);
        out.extend_from_slice(blob);
        let f = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(f.path(), out).unwrap();
        let file = File::open(f.path()).unwrap();
        (f, file)
    }

    fn raw_blob(data: &[u8]) -> Vec<u8> {
        let mut b = Vec::new();
        put_bytes(&mut b, 1, data);
        put_int(&mut b, 2, data.len() as u64);
        b
    }

    fn zlib_blob(data: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        let z = e.finish().unwrap();
        let mut b = Vec::new();
        put_int(&mut b, 2, data.len() as u64);
        put_bytes(&mut b, 3, &z);
        b
    }

    #[test]
    fn reads_dense_and_plain_nodes() {
        let data = block(&[(10, -5), (-3, 20), (7, 7)], &[(50, -40)], None);
        for blob in [raw_blob(&data), zlib_blob(&data)] {
            let (_f, mut file) = file_with_blob(&blob);
            let got = node_bounds(&mut file, 0, &mut Buffers::default()).unwrap();
            // Default granularity of 100.
            assert_eq!(got, Some([-4000, -300, 2000, 5000]));
        }
        let data = block(&[(1, 2)], &[], Some(1000));
        let (_f, mut file) = file_with_blob(&raw_blob(&data));
        assert_eq!(
            node_bounds(&mut file, 0, &mut Buffers::default()).unwrap(),
            Some([2000, 1000, 2000, 1000])
        );
        // 1e-9 × nanodegrees, same as osmpbf's lat().
        assert_eq!(
            to_degrees([2000, 1000, 2000, 1000]),
            [1e-9 * 2000.0, 1e-9 * 1000.0, 1e-9 * 2000.0, 1e-9 * 1000.0]
        );
        // No nodes
        let (_f, mut file) = file_with_blob(&raw_blob(&block(&[], &[], None)));
        assert_eq!(
            node_bounds(&mut file, 0, &mut Buffers::default()),
            Some(None)
        );
    }

    /// Corrupt blobs (real data with modified bytes, or truncated) do not panic.
    #[test]
    fn damaged_blobs_do_not_panic() {
        let pbf = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/sapporo.osm.pbf"
        ))
        .unwrap();
        // First data blob (after the header blob).
        let hl = u32::from_be_bytes(pbf[0..4].try_into().unwrap()) as usize;
        let mut size = 0;
        fields(&pbf[4..4 + hl], |n, v| {
            if let (3, Val::Int(s)) = (n, v) {
                size = s as usize;
            }
        })
        .unwrap();
        let start = 4 + hl + size;
        let hl2 = u32::from_be_bytes(pbf[start..start + 4].try_into().unwrap()) as usize;
        let mut size2 = 0;
        fields(&pbf[start + 4..start + 4 + hl2], |n, v| {
            if let (3, Val::Int(s)) = (n, v) {
                size2 = s as usize;
            }
        })
        .unwrap();
        let blob = &pbf[start..start + 4 + hl2 + size2];
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("b.pbf");
        let mut seed = 42u64;
        let mut rand = move |n: usize| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        // The original blob is readable.
        std::fs::write(&path, blob).unwrap();
        let mut file = File::open(&path).unwrap();
        assert!(matches!(
            node_bounds(&mut file, 0, &mut Buffers::default()),
            Some(Some(_))
        ));
        let mut buf = Buffers::default();
        for i in 0..300 {
            let mut b = blob.to_vec();
            if i % 3 == 0 {
                b.truncate(rand(b.len()));
            } else {
                for _ in 0..1 + rand(4) {
                    let at = rand(b.len());
                    b[at] = rand(256) as u8;
                }
            }
            std::fs::write(&path, &b).unwrap();
            let mut file = File::open(&path).unwrap();
            let _ = node_bounds(&mut file, 0, &mut buf);
        }
        // Modified decompressed PrimitiveBlock.
        let mut raw = Vec::new();
        let mut z: &[u8] = &[];
        fields(&blob[4 + hl2..], |n, v| {
            if let (3, Val::Bytes(b)) = (n, v) {
                z = b;
            }
        })
        .unwrap();
        flate2::read::ZlibDecoder::new(z)
            .read_to_end(&mut raw)
            .unwrap();
        assert!(matches!(block_bounds(&raw), Some(Some(_))));
        for _ in 0..300 {
            let mut b = raw.clone();
            for _ in 0..1 + rand(4) {
                let at = rand(b.len());
                b[at] = rand(256) as u8;
            }
            let _ = block_bounds(&b);
        }
    }

    #[test]
    fn unknown_compression_and_damage_fall_back() {
        let data = block(&[(1, 2)], &[], None);
        // zstd
        let mut b = Vec::new();
        put_int(&mut b, 2, data.len() as u64);
        put_bytes(&mut b, 7, &data);
        let (_f, mut file) = file_with_blob(&b);
        assert_eq!(node_bounds(&mut file, 0, &mut Buffers::default()), None);
        // Decompressed size differs from raw_size.
        let mut z = zlib_blob(&data);
        z[1] += 1;
        let (_f, mut file) = file_with_blob(&z);
        assert_eq!(node_bounds(&mut file, 0, &mut Buffers::default()), None);
        // Truncated.
        let blob = raw_blob(&data);
        let (_f, mut file) = file_with_blob(&blob[..blob.len() - 3]);
        assert_eq!(node_bounds(&mut file, 0, &mut Buffers::default()), None);
        // Mismatched number of lats and lons.
        let mut d = Vec::new();
        let (mut lats, mut lons) = (Vec::new(), Vec::new());
        put_varint(&mut lats, zz(1));
        put_varint(&mut lats, zz(1));
        put_varint(&mut lons, zz(1));
        put_bytes(&mut d, 8, &lats);
        put_bytes(&mut d, 9, &lons);
        let mut g = Vec::new();
        put_bytes(&mut g, 2, &d);
        let mut blk = Vec::new();
        put_bytes(&mut blk, 2, &g);
        let (_f, mut file) = file_with_blob(&raw_blob(&blk));
        assert_eq!(node_bounds(&mut file, 0, &mut Buffers::default()), None);
    }
}
