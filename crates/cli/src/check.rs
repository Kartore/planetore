//! `planetore check`: validates the schema and prints a summary of it (builds no tiles).

use std::fmt::Write as _;

use planetore_core::Value;
use planetore_schema::Schema;

/// Result of the check. Any `problems` make the exit code 1.
pub struct Report {
    pub text: String,
    pub problems: Vec<String>,
    /// Content for `--json` (same items as the text output).
    pub json: serde_json::Value,
}

/// Counts the source files, or says why they are missing.
fn source_files(schema: &Schema, name: &str) -> Result<usize, String> {
    let def = &schema.sources[name];
    match def.expand_paths() {
        Ok(p) if !p.is_empty() && p.iter().all(|p| p.exists()) => {
            // Count readable files inside zips without extracting them.
            let mut n = 0;
            for p in &p {
                if planetore_sources::archive::is_zip(p) {
                    let files = planetore_sources::archive::list_matching(p, def.files())
                        .map_err(|e| format!("{e:#}"))?;
                    if files.is_empty() {
                        return Err(match def.files() {
                            Some(f) => format!(
                                "{} has no readable file matching files: {}",
                                p.display(),
                                f.join(", ")
                            ),
                            None => format!("{} has no readable file", p.display()),
                        });
                    }
                    n += files.len();
                } else {
                    n += 1;
                }
            }
            Ok(n)
        }
        Ok(_) => Err(format!("{} is not there", def.path.display())),
        Err(e) => Err(format!("{e:#}")),
    }
}

/// Column names of an external source, sampled from the first features. None for OSM or
/// unreadable sources.
fn source_columns(schema: &Schema, name: &str) -> Option<std::collections::BTreeSet<String>> {
    const SAMPLE: usize = 2000;
    let def = schema.sources.get(name)?;
    if crate::download::is_url(&def.path.to_string_lossy()) {
        return None;
    }
    let paths = def.expand_paths().ok()?;
    let kind = def.kind.clone().or_else(|| {
        planetore_sources::infer_source_type(&def.path, &paths, def.files()).map(str::to_string)
    })?;
    if kind == "osm" || paths.is_empty() {
        return None;
    }
    // Columns can differ per file (e.g. Natural Earth *.shp), so collect from every file.
    let mut cols = std::collections::BTreeSet::new();
    for path in &paths {
        if !path.exists() || planetore_sources::archive::is_zip(path) {
            return None;
        }
        let mut n = 0;
        let r = planetore_sources::read_external(&kind, path, &def.options, &mut |f| {
            cols.extend(f.props.into_iter().map(|(k, _)| k));
            n += 1;
            if n >= SAMPLE {
                anyhow::bail!("enough");
            }
            Ok(())
        });
        if r.is_err() && n < SAMPLE {
            return None;
        }
    }
    Some(cols)
}

/// Warns when a rule that reads only external sources uses a column those sources lack (catches
/// typos).
fn unknown_tags(schema: &Schema) -> Vec<String> {
    let mut columns = std::collections::BTreeMap::new();
    let mut out = Vec::new();
    for r in &schema.rules {
        let mut known = std::collections::BTreeSet::new();
        let mut all_external = !r.sources.is_empty();
        for s in &r.sources {
            match columns
                .entry(s.as_str())
                .or_insert_with(|| source_columns(schema, s))
            {
                Some(c) => known.extend(c.iter().cloned()),
                None => all_external = false,
            }
        }
        if !all_external || known.is_empty() {
            continue;
        }
        let layer = &schema.layers.get(r.layer).name;
        for tag in r.tag_names() {
            if known.contains(&tag) {
                continue;
            }
            let msg = format!(
                "layer '{layer}': '{tag}' is not a column of {}{}",
                r.sources.join(", "),
                planetore_schema::did_you_mean(&tag, known.iter().map(String::as_str))
            );
            if !out.contains(&msg) {
                out.push(msg);
            }
        }
    }
    out
}

fn zoom_range(min: Option<u8>, max: u8) -> String {
    match min {
        Some(m) if m == max => format!("z{m}"),
        Some(m) => format!("z{m}-{max}"),
        None => format!("z?-{max}"),
    }
}

/// Builds the schema summary. `plugin_layers` are the layer names registered by plugins.
pub fn report(schema: &Schema, plugin_layers: &[(String, Vec<String>)]) -> Report {
    let mut t = String::new();
    let mut problems = Vec::new();
    let mut j_sources = Vec::new();
    let mut j_joins = Vec::new();
    let mut j_layers = Vec::new();
    let _ = writeln!(
        t,
        "schema: {} (z{}-{})",
        schema.name, schema.min_zoom, schema.max_zoom
    );

    if !schema.args.is_empty() {
        let _ = writeln!(t, "\nargs:");
        for (name, v) in &schema.args {
            let _ = writeln!(t, "  {name} = {v}");
        }
    }

    if !schema.defs.is_empty() {
        let _ = writeln!(t, "\ndefs:");
        for (name, body) in &schema.defs {
            let _ = writeln!(t, "  {name} = {body}");
        }
    }

    let o = &schema.output;
    let mut j_output = serde_json::Map::new();
    let mut out_lines = Vec::new();
    if let Some(p) = &o.path {
        out_lines.push(format!("path = {}", p.display()));
        j_output.insert("path".into(), p.display().to_string().into());
    }
    match o.bounds {
        Some(planetore_schema::Bounds::World) => {
            out_lines.push("bounds = world".into());
            j_output.insert("bounds".into(), "world".into());
        }
        Some(planetore_schema::Bounds::Box(b)) => {
            out_lines.push(format!("bounds = {},{},{},{}", b[0], b[1], b[2], b[3]));
            j_output.insert("bounds".into(), serde_json::json!(b));
        }
        None => {}
    }
    if let Some(v) = o.tile_type {
        out_lines.push(format!("tile_type = {}", v.name()));
        j_output.insert("tile_type".into(), v.name().into());
    }
    if let Some(v) = o.tile_compression {
        out_lines.push(format!("tile_compression = {}", v.name()));
        j_output.insert("tile_compression".into(), v.name().into());
    }
    if let Some(v) = o.max_tile_size {
        out_lines.push(format!("max_tile_size = {v} KiB"));
        j_output.insert("max_tile_size".into(), v.into());
    }
    if let Some(v) = o.max_tile_features {
        out_lines.push(format!("max_tile_features = {v}"));
        j_output.insert("max_tile_features".into(), v.into());
    }
    if let Some(v) = o.fail_on_oversize {
        out_lines.push(format!("fail_on_oversize = {v}"));
        j_output.insert("fail_on_oversize".into(), v.into());
    }
    if let Some(v) = o.tilestats {
        out_lines.push(format!("tilestats = {v}"));
        j_output.insert("tilestats".into(), v.into());
    }
    for (k, v) in ["attributes_limit", "sample_values_limit", "values_limit"]
        .iter()
        .zip(o.tilestats_limits)
    {
        if let Some(v) = v {
            out_lines.push(format!("tilestats.{k} = {v}"));
            j_output.insert(format!("tilestats_{k}"), v.into());
        }
    }
    if !out_lines.is_empty() {
        let _ = writeln!(t, "\noutput:");
        for l in out_lines {
            let _ = writeln!(t, "  {l}");
        }
    }

    let _ = writeln!(t, "\nsources:");
    let used = schema.feature_sources();
    for (name, def) in &schema.sources {
        let kind = def
            .kind
            .clone()
            .or_else(|| {
                planetore_sources::infer_source_type(
                    &def.path,
                    &def.expand_paths().unwrap_or_default(),
                    def.files(),
                )
                .map(str::to_string)
            })
            .unwrap_or_else(|| "?".into());
        let state = match source_files(schema, name) {
            // `--source NAME=URL` is downloaded at the start of `build`.
            _ if crate::download::is_url(&def.path.to_string_lossy()) => {
                "URL, `build` downloads it first".to_string()
            }
            // A glob path with unextracted zips from `url` (build stops without --download).
            // Not a problem, same as inputs with or without `url`.
            Ok(n)
                if !def.optional
                    && crate::download::missing_urls(name, def).is_ok_and(|m| !m.is_empty()) =>
            {
                let m = crate::download::missing_urls(name, def).map_or(0, |m| m.len());
                format!("{n} files, {m} missing, `build --download` fetches them")
            }
            Ok(1) => "ok".to_string(),
            Ok(n) => format!("ok ({n} files)"),
            Err(e) if def.optional => format!("missing, optional ({e})"),
            // With `url`, `build --download` can fetch it.
            Err(_) if !def.urls().is_empty() => format!(
                "missing, `build --download` fetches it from {}{}",
                def.urls()[0],
                match def.urls().len() {
                    1 => String::new(),
                    n => format!(" and {} more", n - 1),
                }
            ),
            Err(e) => {
                problems.push(format!("source '{name}': {e}"));
                format!("MISSING ({e})")
            }
        };
        let used_by_features = used.contains(&name.as_str())
            || schema.plugins.iter().any(|p| p.sources.contains(name));
        let note = if used_by_features {
            ""
        } else {
            "  [only for joins]"
        };
        j_sources.push(serde_json::json!({
            "name": name,
            "type": (kind != "?").then_some(kind.as_str()),
            "path": def.path.display().to_string(),
            "state": state,
            "only_for_joins": !used_by_features,
        }));
        let _ = writeln!(
            t,
            "  {name:<20} {kind:<11} {}  {state}{note}",
            def.path.display()
        );
        if kind == "?" {
            problems.push(format!(
                "source '{name}': cannot tell the type from {} (set 'type')",
                def.path.display()
            ));
        }
    }

    if !schema.joins.is_empty() {
        let _ = writeln!(t, "\njoins:");
        for (name, j) in &schema.joins {
            let from = match &j.layer {
                Some(l) => format!("{}/{l}", j.source),
                None => j.source.clone(),
            };
            let geom = if j.with_geometry { ", geometry" } else { "" };
            let _ = writeln!(t, "  {name:<24} {from} by {}{geom}", j.key);
            j_joins.push(serde_json::json!({
                "name": name,
                "source": j.source,
                "layer": j.layer,
                "key": j.key,
                "geometry": j.with_geometry,
            }));
        }
    }

    let mut j_patches = Vec::new();
    if !schema.patches.is_empty() {
        let _ = writeln!(t, "\npatches:");
        for p in &schema.patches {
            let mask = planetore_schema::expand_glob(&p.mask)
                .and_then(|paths| planetore_patch::load_mask(&paths, None));
            let state = match &mask {
                Ok(m) => format!("{} polygons", m.polygon_count()),
                Err(e) => {
                    problems.push(format!("patch '{}': mask: {e:#}", p.name));
                    "MASK UNREADABLE".to_string()
                }
            };
            let mode = match p.mode {
                planetore_schema::PatchMode::Clip => "clip",
                planetore_schema::PatchMode::Drop => "drop",
            };
            let layers = p
                .layers
                .as_ref()
                .map_or(String::new(), |l| format!(" in {}", l.join(", ")));
            let insert = p
                .insert_source
                .as_ref()
                .map_or(String::new(), |s| format!(", inserts source '{s}'"));
            let _ = writeln!(
                t,
                "  {:<24} {mode} {}{layers} under {} ({state}){insert}",
                p.name,
                p.targets.join(", "),
                p.mask.display()
            );
            j_patches.push(serde_json::json!({
                "name": p.name,
                "mode": mode,
                "targets": p.targets,
                "layers": p.layers,
                "mask": p.mask.display().to_string(),
                "mask_polygons": mask.as_ref().ok().map(|m| m.polygon_count()),
                "insert_source": p.insert_source,
            }));
        }
    }

    let rels = schema.relations.value_names();
    if !rels.is_empty() {
        let _ = writeln!(t, "\nrelations:");
        for (name, values) in rels {
            let _ = writeln!(t, "  {name:<24} values: {}", values.join(", "));
        }
    }

    if let Some(w) = &schema.wikidata {
        let state = match planetore_core::wikidata::Translations::load(&w.path) {
            Ok(t) => format!("{} items", t.len()),
            Err(_) if w.optional && !w.path.exists() => "missing, optional".to_string(),
            Err(e) => {
                problems.push(format!("wikidata: {e:#}"));
                "unreadable".to_string()
            }
        };
        let _ = writeln!(t, "\nwikidata: {} ({state})", w.path.display());
    } else if schema.rules.iter().any(|r| r.uses_wikidata()) {
        // Not a problem: it may be given with `build --wikidata`.
        let _ = writeln!(
            t,
            "\nwikidata: none (wikidata_name() gives null unless build gets --wikidata FILE)"
        );
    }

    if let Some(sg) = &schema.joins.segmenter {
        let state = match sg.pending_download() {
            Some(d) => format!(
                "not downloaded yet ({}; `build --download` fetches {} into it)",
                d.path.display(),
                d.dictionary.name
            ),
            None if sg.is_on() => "on".into(),
            None => "off (dictionary missing, optional)".into(),
        };
        let mut layers: Vec<&str> = Vec::new();
        let mut attrs = String::new();
        for r in &schema.rules {
            if let Some((_, a)) = &r.segment {
                let name = schema.layers.get(r.layer).name.as_str();
                if !layers.contains(&name) {
                    layers.push(name);
                }
                attrs = a.join(", ");
            }
        }
        let engine = schema.segmenter_engine.as_deref().unwrap_or("sudachi");
        let _ = writeln!(t, "\nsegmenter: {engine}, {state}");
        if !layers.is_empty() {
            let _ = writeln!(t, "  {attrs} in {}", layers.join(", "));
        }
        if let Some(s) = sg.get() {
            let (names, words) = s.readings_info();
            if names > 0 {
                let _ = writeln!(t, "  readings: {names} names, {words} words learned");
            }
        }
        let mut rz_layers: Vec<&str> = Vec::new();
        for r in &schema.rules {
            if r.romanize.is_some() {
                let name = schema.layers.get(r.layer).name.as_str();
                if !rz_layers.contains(&name) {
                    rz_layers.push(name);
                }
            }
        }
        if let Some(s) = sg.get().filter(|_| !rz_layers.is_empty()) {
            let st = s.style;
            let _ = writeln!(
                t,
                "  romanize: long vowels {:?}, {} spelling{}",
                st.long,
                if st.traditional {
                    "traditional"
                } else {
                    "modern"
                },
                if rz_layers.is_empty() {
                    String::new()
                } else {
                    format!(", name:latin in {}", rz_layers.join(", "))
                }
            );
        }
    }

    if !schema.joins.collects.is_empty() {
        let _ = writeln!(t, "\ncollect:");
        for (name, c) in &schema.joins.collects {
            let _ = writeln!(
                t,
                "  {name:<24} from {} ({})",
                c.sources.join(", "),
                c.describe()
            );
        }
    }

    let _ = writeln!(t, "\nlayers:");
    for info in schema.layers.iter() {
        let id = schema.layers.id(&info.name);
        let rules: Vec<_> = schema
            .rules
            .iter()
            .filter(|r| Some(r.layer) == id)
            .collect();
        let owner = plugin_layers
            .iter()
            .find(|(_, ls)| ls.contains(&info.name))
            .map(|(p, _)| p.as_str());
        let detail = match owner {
            Some(p) => format!("plugin {p}"),
            None => {
                let deferred = rules.iter().filter(|r| r.defer.is_some()).count();
                let mut d = format!(
                    "{} rule{}",
                    rules.len(),
                    if rules.len() == 1 { "" } else { "s" }
                );
                if deferred > 0 {
                    d += &format!(" ({deferred} deferred)");
                }
                d
            }
        };
        // Smallest of the min zooms written as constants.
        let min = if owner.is_some() {
            Some(info.min_zoom)
        } else {
            rules
                .iter()
                .filter_map(|r| r.min_zoom.constants())
                .flatten()
                .filter_map(|v| match v {
                    Value::Int(i) => Some(i.clamp(0, 255) as u8),
                    _ => None,
                })
                .min()
        };
        let max = if owner.is_some() {
            info.max_zoom
        } else {
            rules
                .iter()
                .map(|r| r.max_zoom)
                .max()
                .unwrap_or(info.max_zoom)
        };
        let _ = writeln!(
            t,
            "  {:<20} {:<8} {detail}",
            info.name,
            zoom_range(min.or(Some(info.min_zoom)), max)
        );
        j_layers.push(serde_json::json!({
            "id": info.name,
            "minzoom": min.unwrap_or(info.min_zoom),
            "maxzoom": max,
            "plugin": owner,
            "rules": owner.is_none().then_some(rules.len()),
            "deferred_rules": owner.is_none().then(|| rules.iter().filter(|r| r.defer.is_some()).count()),
            "fields": info.fields.iter().map(|(k, v)| (k.clone(), serde_json::Value::from(v.to_string()))).collect::<serde_json::Map<_, _>>(),
        }));
        if !info.fields.is_empty() {
            let fields: Vec<String> = info
                .fields
                .iter()
                .filter(|(k, _)| {
                    !k.starts_with("name:")
                        || k.as_str() == "name:latin"
                        || k.as_str() == "name:nonlatin"
                })
                .map(|(k, v)| format!("{k}: {v}"))
                .collect();
            let langs = info.fields.len() - fields.len();
            let mut line = fields.join(", ");
            if langs > 0 {
                let _ = write!(line, " (+{langs} name:xx)");
            }
            let _ = writeln!(t, "    {line}");
        }
        if owner.is_none() && rules.is_empty() {
            problems.push(format!("layer '{}' has no features", info.name));
        }
    }

    let warnings: Vec<String> = schema
        .warnings
        .iter()
        .cloned()
        .chain(unknown_tags(schema))
        .collect();
    if !warnings.is_empty() {
        let _ = writeln!(t, "\nwarnings:");
        for w in &warnings {
            let _ = writeln!(t, "  {w}");
        }
    }
    let mut json = serde_json::json!({
        "name": schema.name,
        "minzoom": schema.min_zoom,
        "maxzoom": schema.max_zoom,
        "args": schema.args.iter().map(|(k, v)| (k.clone(), serde_json::Value::from(v.to_string()))).collect::<serde_json::Map<_, _>>(),
        "defs": schema.defs,
        "output": j_output,
        "sources": j_sources,
        "joins": j_joins,
        "layers": j_layers,
        "warnings": warnings,
        "problems": problems,
        "ok": problems.is_empty(),
    });
    if !j_patches.is_empty() {
        json["patches"] = j_patches.into();
    }
    Report {
        text: t,
        problems,
        json,
    }
}
