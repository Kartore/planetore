//! Guards for the files a command writes: no output may be an input or another output, and
//! auxiliary outputs (stats JSON, saved schemas, TSVs) are replaced only once fully written.
//! The path logic is [`planetore_core::paths`], shared with the tile writers.

use std::path::Path;

use anyhow::{Result, bail};
use planetore_core::paths::{is_under, protect, protected_input_at, same_or_case_alias};

/// Errors if an output (`(what, path)`, e.g. `("--stats-json", ...)`) is one of the inputs
/// (including a Shapefile's companion files, or an existing file inside an input directory), the
/// same file as another output, or inside a directory output (`tiles/metadata.json` of `-o
/// tiles/`). Run before any work, and again just before writing an auxiliary output (when the
/// directories exist): the output would replace the input, or one output would overwrite another.
pub fn check<'a>(
    outputs: &[(&str, &Path)],
    inputs: impl IntoIterator<Item = &'a Path>,
) -> Result<()> {
    // Registered for the whole run: every writer checks again just before renaming into place
    protect(inputs);
    for (i, (what, out)) in outputs.iter().enumerate() {
        if let Some(input) = protected_input_at(out) {
            bail!(
                "the {what} {} is also an input ({}); writing it would replace the input (choose another path)",
                out.display(),
                input.display()
            );
        }
        for (other, o) in &outputs[..i] {
            if same_or_case_alias(out, o) {
                bail!(
                    "the {other} and the {what} are the same file ({}); give them different paths",
                    out.display()
                );
            }
            for (dir_what, dir, inner_what, inner) in [(other, o, what, out), (what, out, other, o)]
            {
                if planetore_core::output::Format::of(dir) == planetore_core::output::Format::Files
                    && is_under(inner, dir)
                {
                    bail!(
                        "the {inner_what} {} is inside the {dir_what} directory {}, which is \
                         written with tiles and metadata.json; put it elsewhere",
                        inner.display(),
                        dir.display()
                    );
                }
            }
        }
    }
    Ok(())
}

/// [`check`]s again once the parent directory exists, then [`write_replacing`]s `path` (the
/// entry of `outputs` named `what`); the checks run again just before renaming into place.
pub fn write_checked<'a>(
    what: &str,
    path: &Path,
    data: &[u8],
    outputs: &[(&str, &Path)],
    inputs: impl IntoIterator<Item = &'a Path>,
) -> Result<()> {
    planetore_core::output::create_parent_dir(path)?;
    let mut all = vec![(what, path)];
    all.extend(outputs.iter().copied().filter(|(_, p)| *p != path));
    check(&all, inputs)?;
    // Once more after writing (the inputs stay registered), with the other outputs possibly made
    // meanwhile
    planetore_core::paths::write_replacing(path, data, |_| check(&all, std::iter::empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_outputs_against_inputs_and_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::write(d.join("in.pbf"), "x").unwrap();
        let (input, out, stats) = (d.join("in.pbf"), d.join("o.pmtiles"), d.join("s.json"));
        assert!(check(&[("output", &out), ("--stats-json", &stats)], [&*input]).is_ok());
        let e = check(&[("output", &out), ("--stats-json", &input)], [&*input]).unwrap_err();
        assert!(e.to_string().contains("--stats-json"), "{e}");
        let e = check(&[("output", &out), ("--stats-json", &out)], [&*input]).unwrap_err();
        assert!(e.to_string().contains("same file"), "{e}");
        let new = d.join("fresh/../in.pbf");
        assert!(check(&[("output", &out), ("--stats-json", &new)], [&*input]).is_err());
        let upper = d.join("O.PMTILES");
        assert!(check(&[("output", &out), ("--stats-json", &upper)], [&*input]).is_err());
        // Inside a directory output
        let tiles = d.join("tiles/");
        let e = check(
            &[
                ("output", &tiles),
                ("--stats-json", &d.join("tiles/metadata.json")),
            ],
            [&*input],
        )
        .unwrap_err();
        assert!(e.to_string().contains("inside the output directory"), "{e}");
        assert!(check(&[("output", &tiles), ("--stats-json", &stats)], [&*input]).is_ok());
        // A Shapefile's companion files
        for ext in ["shp", "dbf", "shx", "prj", "cpg"] {
            std::fs::write(d.join(format!("areas.{ext}")), "x").unwrap();
        }
        let shp = d.join("areas.shp");
        let e = check(&[("--save-schema", &d.join("areas.dbf"))], [&*shp]).unwrap_err();
        assert!(e.to_string().contains("also an input"), "{e}");
        assert!(check(&[("--save-schema", &d.join("areas.cpg"))], [&*shp]).is_err());
        assert!(check(&[("--save-schema", &d.join("areas.yaml"))], [&*shp]).is_ok());
        std::fs::write(d.join("areas.pmtiles"), "x").unwrap();
        assert!(check(&[("output", &d.join("areas.pmtiles"))], [&*shp]).is_ok());
        // A companion that does not exist yet is not written either
        assert!(check(&[("--save-schema", &d.join("areas.qix"))], [&*shp]).is_err());
        // An existing file inside an input directory
        std::fs::create_dir(d.join("dict")).unwrap();
        std::fs::write(d.join("dict/matrix.def"), "x").unwrap();
        let dict = d.join("dict");
        assert!(check(&[("--stats-json", &d.join("dict/matrix.def"))], [&*dict]).is_err());
        assert!(check(&[("--stats-json", &d.join("dict/new.json"))], [&*dict]).is_ok());
    }
}
