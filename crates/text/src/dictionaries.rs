//! Dictionaries that `planetore dict download` and `build --download` can fetch (the schema's
//! `segmenter: {download: NAME}`). Versions and checksums are pinned: the Sudachi dictionary is the
//! V1 format that sudachi.rs 0.7 reads, and the Lindera ones match the pinned lindera crate.

/// A downloadable dictionary
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dictionary {
    /// Name in `segmenter: {download: NAME}`
    pub name: &'static str,
    /// The `segmenter:` engine that reads it
    pub engine: &'static str,
    pub version: &'static str,
    pub license: &'static str,
    pub url: &'static str,
    /// SHA-256 of the file at `url` (hex)
    pub sha256: &'static str,
    /// Download size (bytes)
    pub size: u64,
    pub layout: Layout,
}

/// Where the dictionary is inside the downloaded zip
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// One file, `member`, becomes the `dictionary:` file; files under `licenses` (a directory in
    /// the zip) go next to it
    File {
        member: &'static str,
        licenses: &'static str,
    },
    /// The zip's directory `root` becomes the `dictionary:` directory
    Dir { root: &'static str },
}

/// A dictionary released by Lindera (matches the pinned lindera crate, 7.3.0)
macro_rules! lindera {
    ($name:literal, $license:literal, $sha256:literal, $size:literal) => {
        Dictionary {
            name: concat!("lindera-", $name),
            engine: "lindera",
            version: "7.3.0",
            license: $license,
            url: concat!(
                "https://github.com/lindera/lindera/releases/download/v7.3.0/lindera-",
                $name,
                "-7.3.0.zip"
            ),
            sha256: $sha256,
            size: $size,
            layout: Layout::Dir {
                root: concat!("lindera-", $name),
            },
        }
    };
}

pub const DICTIONARIES: &[Dictionary] = &[
    Dictionary {
        name: "sudachidict-core",
        engine: "sudachi",
        version: "20261015",
        license: "Apache-2.0",
        // The sudachidict_core wheel on PyPI (Works Applications); the zips on the SudachiDict
        // download site are an older format sudachi.rs 0.7 cannot read
        url: "https://files.pythonhosted.org/packages/py3/s/sudachidict-core/\
              sudachidict_core-20261015-py3-none-any.whl",
        sha256: "6d7774b518e64c88a0578975d569590b3dae3b3c834f166486aa611879ee9d98",
        size: 76_937_301,
        layout: Layout::File {
            member: "sudachidict_core/resources/system.dic",
            licenses: "sudachidict_core-20261015.dist-info/licenses",
        },
    },
    lindera!(
        "ipadic",
        "IPADIC license",
        "fdf5e04c40be2d49d98610d875ac575fac21ffc67463a8bf808ec717d72d6451",
        10_519_912
    ),
    lindera!(
        "unidic",
        "BSD-3-Clause",
        "8707aef1076306dcae951153b8a6fe306b10e92fec298fae0f40a4e2fc1cc901",
        46_359_995
    ),
    lindera!(
        "sudachidict",
        "Apache-2.0",
        "324e4fb17444c3dfc5850067b8b08690c9c5dc8bc697b605afb8eb8cc55ea793",
        131_412_463
    ),
    lindera!(
        "ipadic-neologd",
        "Apache-2.0 and IPADIC license",
        "6fa2e24601c24688160b11d743e59a4803af2c7eb22ea2aec4448d1e3aa35927",
        141_644_798
    ),
];

/// The dictionary named `name`
pub fn find(name: &str) -> Option<&'static Dictionary> {
    DICTIONARIES.iter().find(|d| d.name == name)
}

/// Names of all dictionaries (for messages)
pub fn names() -> Vec<&'static str> {
    DICTIONARIES.iter().map(|d| d.name).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog() {
        for d in DICTIONARIES {
            assert_eq!(d.sha256.len(), 64, "{}", d.name);
            assert!(d.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
            assert!(
                d.url.starts_with("https://") && !d.url.contains(' '),
                "{}",
                d.url
            );
            assert_eq!(find(d.name), Some(d));
            if let Layout::Dir { root } = d.layout {
                assert_eq!(root, d.name);
                assert!(
                    d.url.ends_with(&format!("/{root}-{}.zip", d.version)),
                    "{}",
                    d.url
                );
            }
        }
        assert_eq!(names().len(), 5);
        assert!(find("ipadic").is_none());
    }
}
