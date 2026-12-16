//! Conversion between transverse Mercator (Japan Plane Rectangular CS, UTM) and lon/lat.
//!
//! Krüger series on the GRS80 ellipsoid up to order n^5: the same formulas as GSI's plane rectangular
//! conversion (Kawase 2011), error below 1 mm. The WGS84/GRS80 difference (~1e-11 in flattening) is
//! ignored. Tokyo Datum coordinates use the same formulas on the Bessel ellipsoid, then
//! [`tokyo_to_wgs84`] converts lon/lat.

/// Kind of transverse Mercator projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tm {
    /// Japan Plane Rectangular CS (zones 1–19).
    JapanPlane(u8),
    /// UTM (zones 1–60; southern hemisphere uses a 10,000 km false northing).
    Utm { zone: u8, south: bool },
}

/// Origins of the Japan Plane Rectangular CS (latitude, longitude; degrees and minutes).
const JAPAN_ORIGINS: [(f64, f64, f64); 19] = [
    (33.0, 129.0, 30.0),
    (33.0, 131.0, 0.0),
    (36.0, 132.0, 10.0),
    (33.0, 133.0, 30.0),
    (36.0, 134.0, 20.0),
    (36.0, 136.0, 0.0),
    (36.0, 137.0, 10.0),
    (36.0, 138.0, 30.0),
    (36.0, 139.0, 50.0),
    (40.0, 140.0, 50.0),
    (44.0, 140.0, 15.0),
    (44.0, 142.0, 15.0),
    (44.0, 144.0, 15.0),
    (26.0, 142.0, 0.0),
    (26.0, 127.0, 30.0),
    (26.0, 124.0, 0.0),
    (26.0, 131.0, 0.0),
    (20.0, 136.0, 0.0),
    (26.0, 154.0, 0.0),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ellipsoid {
    /// GRS80 (JGD2000 / JGD2011; treated as WGS84).
    Grs80,
    /// Bessel 1841 (Tokyo Datum).
    Bessel,
}

impl Ellipsoid {
    /// Semi-major axis and flattening.
    fn af(self) -> (f64, f64) {
        match self {
            Ellipsoid::Grs80 => (6_378_137.0, 1.0 / 298.257_222_101),
            Ellipsoid::Bessel => (6_377_397.155, 1.0 / 299.152_813),
        }
    }
}

/// Three-parameter shift from Tokyo Datum to WGS84 (EPSG:15484 "Tokyo to WGS 84 (108)", PROJ's
/// default). Accuracy is about 9 m; no regional correction (TKY2JGD).
const TOKYO_SHIFT: [f64; 3] = [-146.414, 507.337, 680.507];

/// Tokyo Datum lon/lat (degrees) to WGS84 lon/lat (degrees), shifted in geocentric coordinates
/// (height assumed 0).
pub fn tokyo_to_wgs84(lon: f64, lat: f64) -> (f64, f64) {
    shift_datum(lon, lat, Ellipsoid::Bessel, Ellipsoid::Grs80, 1.0)
}

/// WGS84 lon/lat (degrees) to Tokyo Datum lon/lat (degrees).
pub fn wgs84_to_tokyo(lon: f64, lat: f64) -> (f64, f64) {
    shift_datum(lon, lat, Ellipsoid::Grs80, Ellipsoid::Bessel, -1.0)
}

fn shift_datum(lon: f64, lat: f64, from: Ellipsoid, to: Ellipsoid, sign: f64) -> (f64, f64) {
    let (a, f) = from.af();
    let e2 = f * (2.0 - f);
    let (phi, lam) = (lat.to_radians(), lon.to_radians());
    let n = a / (1.0 - e2 * phi.sin().powi(2)).sqrt();
    let x = n * phi.cos() * lam.cos() + sign * TOKYO_SHIFT[0];
    let y = n * phi.cos() * lam.sin() + sign * TOKYO_SHIFT[1];
    let z = n * (1.0 - e2) * phi.sin() + sign * TOKYO_SHIFT[2];
    // Geocentric to lon/lat: Bowring's formula for the initial value, then iterate.
    let (a, f) = to.af();
    let e2 = f * (2.0 - f);
    let p = x.hypot(y);
    let mut phi = z.atan2(p * (1.0 - e2));
    for _ in 0..5 {
        let n = a / (1.0 - e2 * phi.sin().powi(2)).sqrt();
        let h = p / phi.cos() - n;
        phi = z.atan2(p * (1.0 - e2 * n / (n + h)));
    }
    (y.atan2(x).to_degrees(), phi.to_degrees())
}

struct Params {
    lat0: f64,
    lon0: f64,
    k0: f64,
    false_easting: f64,
    false_northing: f64,
}

struct Series {
    /// Scaled meridian arc coefficient (Ā).
    a_bar: f64,
    alpha: [f64; 5],
    beta: [f64; 5],
    delta: [f64; 5],
    /// Coefficient inside atanh: 2√n/(1+n).
    e_like: f64,
}

/// Series for scale `k0` and ellipsoid (built once per ellipsoid for 0.9999 (Japan Plane) and
/// 0.9996 (UTM)).
fn series_for(k0: f64, ell: Ellipsoid) -> &'static Series {
    use std::sync::OnceLock;
    static CACHE: [OnceLock<Series>; 4] = [const { OnceLock::new() }; 4];
    let i = usize::from(k0 != 0.9999) + 2 * usize::from(ell == Ellipsoid::Bessel);
    CACHE[i].get_or_init(|| series(k0, ell))
}

/// Scaled meridian arc length up to the origin latitude (0 for UTM, whose origin latitude is 0).
fn origin_northing(tm: Tm, s: &Series, lat0: f64, ell: Ellipsoid) -> f64 {
    use std::sync::OnceLock;
    static JAPAN: [OnceLock<[f64; 19]>; 2] = [const { OnceLock::new() }; 2];
    match tm {
        Tm::JapanPlane(z) => JAPAN[usize::from(ell == Ellipsoid::Bessel)].get_or_init(|| {
            JAPAN_ORIGINS
                .map(|(lat, _, _)| raw_forward(series_for(0.9999, ell), lat.to_radians(), 0.0).0)
        })[(z - 1) as usize],
        Tm::Utm { .. } => raw_forward(s, lat0.to_radians(), 0.0).0,
    }
}

fn series(k0: f64, ell: Ellipsoid) -> Series {
    let (a, f) = ell.af();
    let n = f / (2.0 - f);
    let (n2, n3, n4, n5) = (n * n, n.powi(3), n.powi(4), n.powi(5));
    Series {
        a_bar: k0 * a / (1.0 + n) * (1.0 + n2 / 4.0 + n4 / 64.0),
        alpha: [
            n / 2.0 - 2.0 * n2 / 3.0 + 5.0 * n3 / 16.0 + 41.0 * n4 / 180.0 - 127.0 * n5 / 288.0,
            13.0 * n2 / 48.0 - 3.0 * n3 / 5.0 + 557.0 * n4 / 1440.0 + 281.0 * n5 / 630.0,
            61.0 * n3 / 240.0 - 103.0 * n4 / 140.0 + 15061.0 * n5 / 26880.0,
            49561.0 * n4 / 161280.0 - 179.0 * n5 / 168.0,
            34729.0 * n5 / 80640.0,
        ],
        beta: [
            n / 2.0 - 2.0 * n2 / 3.0 + 37.0 * n3 / 96.0 - n4 / 360.0 - 81.0 * n5 / 512.0,
            n2 / 48.0 + n3 / 15.0 - 437.0 * n4 / 1440.0 + 46.0 * n5 / 105.0,
            17.0 * n3 / 480.0 - 37.0 * n4 / 840.0 - 209.0 * n5 / 4480.0,
            4397.0 * n4 / 161280.0 - 11.0 * n5 / 504.0,
            4583.0 * n5 / 161280.0,
        ],
        delta: [
            2.0 * n - 2.0 * n2 / 3.0 - 2.0 * n3 + 116.0 * n4 / 45.0 + 26.0 * n5 / 45.0,
            7.0 * n2 / 3.0 - 8.0 * n3 / 5.0 - 227.0 * n4 / 45.0 + 2704.0 * n5 / 315.0,
            56.0 * n3 / 15.0 - 136.0 * n4 / 35.0 - 1262.0 * n5 / 105.0,
            4279.0 * n4 / 630.0 - 332.0 * n5 / 35.0,
            4174.0 * n5 / 315.0,
        ],
        e_like: 2.0 * n.sqrt() / (1.0 + n),
    }
}

impl Tm {
    /// From an EPSG code (Japan Plane Rectangular CS, UTM).
    pub fn from_epsg(code: i64) -> Option<Self> {
        let c = code as i32;
        Some(match c {
            // JGD2011 / JGD2000 Japan Plane Rectangular CS
            6669..=6687 => Tm::JapanPlane((c - 6668) as u8),
            2443..=2461 => Tm::JapanPlane((c - 2442) as u8),
            // JGD2011 / JGD2000 UTM zones 51–55 (Tokyo Datum 3092–3096 are handled in
            // `Crs::from_epsg`)
            6688..=6692 => Tm::Utm {
                zone: (c - 6688 + 51) as u8,
                south: false,
            },
            3097..=3101 => Tm::Utm {
                zone: (c - 3097 + 51) as u8,
                south: false,
            },
            // WGS84 UTM
            32601..=32660 => Tm::Utm {
                zone: (c - 32600) as u8,
                south: false,
            },
            32701..=32760 => Tm::Utm {
                zone: (c - 32700) as u8,
                south: true,
            },
            // ETRS89 UTM zones 28–38, NAD83 UTM zones 1–23
            25828..=25838 => Tm::Utm {
                zone: (c - 25800) as u8,
                south: false,
            },
            26901..=26923 => Tm::Utm {
                zone: (c - 26900) as u8,
                south: false,
            },
            _ => return None,
        })
    }

    fn params(self) -> Params {
        match self {
            Tm::JapanPlane(z) => {
                let (lat, lon, min) = JAPAN_ORIGINS[(z - 1) as usize];
                Params {
                    lat0: lat,
                    lon0: lon + min / 60.0,
                    k0: 0.9999,
                    false_easting: 0.0,
                    false_northing: 0.0,
                }
            }
            Tm::Utm { zone, south } => Params {
                lat0: 0.0,
                lon0: zone as f64 * 6.0 - 183.0,
                k0: 0.9996,
                false_easting: 500_000.0,
                false_northing: if south { 10_000_000.0 } else { 0.0 },
            },
        }
    }

    /// Lon/lat (degrees) to (easting, northing) in meters.
    pub fn forward(self, lon: f64, lat: f64) -> (f64, f64) {
        self.forward_on(Ellipsoid::Grs80, lon, lat)
    }

    /// (easting, northing) in meters to lon/lat (degrees).
    pub fn inverse(self, x: f64, y: f64) -> (f64, f64) {
        self.inverse_on(Ellipsoid::Grs80, x, y)
    }

    /// Lon/lat (degrees) to (easting, northing) in meters on ellipsoid `ell`.
    pub fn forward_on(self, ell: Ellipsoid, lon: f64, lat: f64) -> (f64, f64) {
        let p = self.params();
        let s = series_for(p.k0, ell);
        let (northing, easting) = raw_forward(s, lat.to_radians(), (lon - p.lon0).to_radians());
        let n0 = origin_northing(self, s, p.lat0, ell);
        (easting + p.false_easting, northing - n0 + p.false_northing)
    }

    /// (easting, northing) in meters to lon/lat (degrees) on ellipsoid `ell`.
    pub fn inverse_on(self, ell: Ellipsoid, x: f64, y: f64) -> (f64, f64) {
        let p = self.params();
        let s = series_for(p.k0, ell);
        let n0 = origin_northing(self, s, p.lat0, ell);
        let xi = (y - p.false_northing + n0) / s.a_bar;
        let eta = (x - p.false_easting) / s.a_bar;
        let mut xi1 = xi;
        let mut eta1 = eta;
        for (j, b) in s.beta.iter().enumerate() {
            let k = 2.0 * (j + 1) as f64;
            xi1 -= b * (k * xi).sin() * (k * eta).cosh();
            eta1 -= b * (k * xi).cos() * (k * eta).sinh();
        }
        let chi = (xi1.sin() / eta1.cosh()).asin();
        let mut lat = chi;
        for (j, d) in s.delta.iter().enumerate() {
            lat += d * (2.0 * (j + 1) as f64 * chi).sin();
        }
        let dlon = eta1.sinh().atan2(xi1.cos());
        (p.lon0 + dlon.to_degrees(), lat.to_degrees())
    }
}

/// (northing, easting) of a point `dlon` radians from the central meridian (origin latitude 0, no
/// false origin).
fn raw_forward(s: &Series, lat: f64, dlon: f64) -> (f64, f64) {
    let sin = lat.sin();
    let t = (sin.atanh() - s.e_like * (s.e_like * sin).atanh()).sinh();
    let xi1 = t.atan2(dlon.cos());
    let eta1 = (dlon.sin() / (1.0 + t * t).sqrt()).atanh();
    let mut xi = xi1;
    let mut eta = eta1;
    for (j, a) in s.alpha.iter().enumerate() {
        let k = 2.0 * (j + 1) as f64;
        xi += a * (k * xi1).sin() * (k * eta1).cosh();
        eta += a * (k * xi1).cos() * (k * eta1).sinh();
    }
    (s.a_bar * xi, s.a_bar * eta)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Compares against values converted with pyproj (PROJ).
    #[test]
    fn matches_proj() {
        let cases = [
            (
                6677,
                141.3508,
                43.0686,
                123586.59693060789,
                785837.4561605069,
            ),
            (
                6680,
                141.3508,
                43.0686,
                -73232.9002475997,
                -103078.69408112977,
            ),
            (
                6677,
                139.7671,
                35.6812,
                -5995.185165946433,
                -35367.230132542936,
            ),
            (
                2451,
                139.7671,
                35.6812,
                -5995.185165946433,
                -35367.230132542936,
            ),
            (
                6669,
                130.4017,
                33.5902,
                83694.23467832567,
                65816.74690383826,
            ),
            (
                6691,
                141.3508,
                43.0686,
                528561.3119580444,
                4768492.462522015,
            ),
            (
                32654,
                141.3508,
                43.0686,
                528561.3119578256,
                4768492.462639748,
            ),
            (
                32754,
                151.2093,
                -33.8688,
                1446151.3250614484,
                6205113.148570893,
            ),
            (6687, 153.98, 24.28, -2030.40517676232, -190513.85055856),
            (6684, 127.68, 26.21, 367894.21018042404, 28486.28687181223),
        ];
        for (code, lon, lat, x, y) in cases {
            let tm = Tm::from_epsg(code).unwrap();
            let (fx, fy) = tm.forward(lon, lat);
            // A point 7 degrees from the central meridian (32754) is also within 1 cm.
            assert!(
                (fx - x).abs() < 0.01 && (fy - y).abs() < 0.01,
                "EPSG:{code} forward {fx} {fy} vs {x} {y}"
            );
            let (ilon, ilat) = tm.inverse(x, y);
            assert!(
                (ilon - lon).abs() < 1e-8 && (ilat - lat).abs() < 1e-8,
                "EPSG:{code} inverse {ilon} {ilat} vs {lon} {lat}"
            );
        }
        // The origin maps to (0, 0).
        let (x, y) = Tm::JapanPlane(9).forward(139.0 + 50.0 / 60.0, 36.0);
        assert!(x.abs() < 1e-6 && y.abs() < 1e-6);
        assert_eq!(Tm::from_epsg(4326), None);
    }
}
