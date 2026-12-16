//! `planetore wikidata`: fetches translations of names for OSM `wikidata` tags from the Wikidata
//! SPARQL endpoint and writes the file read by `build --wikidata` (same format as Planetiler's
//! `wikidata_names.json`).
//!
//! Provenance: the query shape and batch size (5000) follow Planetiler's `util/Wikidata.java`
//! (Apache-2.0).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use planetore_core::wikidata::Translations;

pub const DEFAULT_ENDPOINT: &str = "https://query.wikidata.org/bigdata/namespace/wdq/sparql";

#[derive(clap::Args)]
pub struct WikidataArgs {
    /// OSM PBF or schema (collects QIDs of features with `name` and `wikidata`)
    ///
    /// With a schema, reads its OSM PBF; without `-o`, writes to the schema's `wikidata:` file.
    #[arg(required = true)]
    inputs: Vec<PathBuf>,
    /// Output file; if it exists, only QIDs not yet in it are fetched and added
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Override a schema source path (as in build, e.g. --source osm=data/hokkaido.osm.pbf)
    #[arg(long = "source", value_name = "NAME=PATH")]
    sources: Vec<String>,
    /// Value for a schema argument (`args:`), as in build
    #[arg(long = "arg", value_name = "NAME=VALUE")]
    args: Vec<String>,
    /// Number of QIDs per query
    #[arg(long, default_value_t = 5000, value_parser = clap::value_parser!(u32).range(1..=50000))]
    batch: u32,
    /// SPARQL endpoint
    #[arg(long, default_value = DEFAULT_ENDPOINT)]
    endpoint: String,
    /// Refetch entries older than this (`30d`, `12h`, `90m`, `2w`; Planetiler's
    /// `--wikidata-max-age`)
    ///
    /// Only entries present in the current PBF are refetched.
    #[arg(long, value_parser = parse_age)]
    max_age: Option<Duration>,
    /// Maximum number of QIDs to fetch (for testing; Planetiler's `--wikidata-update-limit`)
    #[arg(long)]
    limit: Option<usize>,
}

/// Duration like `30d` (s, m, h, d, w)
fn parse_age(s: &str) -> Result<Duration, String> {
    let s = s.trim();
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (n, unit) = s.split_at(split);
    let n: u64 = n
        .parse()
        .map_err(|_| format!("expected a number and a unit (s, m, h, d, w) like 30d, got {s:?}"))?;
    let secs = match unit.trim() {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" | "" => 86400,
        "w" => 7 * 86400,
        u => return Err(format!("unknown unit {u:?} (use s, m, h, d or w)")),
    };
    Ok(Duration::from_secs(n.saturating_mul(secs)))
}

pub fn run(args: WikidataArgs) -> Result<()> {
    let (pbfs, schemas) = crate::pbf_inputs(&args.inputs, &args.sources, &args.args)?;
    let schema_output = schemas
        .iter()
        .find_map(|s| s.wikidata.as_ref())
        .map(|w| w.path.clone());
    let output = args
        .output
        .clone()
        .or(schema_output)
        .context("give the output with -o FILE (or write `wikidata: FILE` in the schema)")?;
    // The inputs given (schemas too), the PBFs they name and what the schemas read, except the
    // Wikidata tables they name: those are what this writes
    let mut inputs: Vec<PathBuf> = args.inputs.iter().chain(&pbfs).cloned().collect();
    for s in &schemas {
        inputs.extend(s.read_files_besides(planetore_schema::Maintained::Wikidata));
    }
    crate::ensure_output_is_not_an_input(&output, inputs.iter().map(PathBuf::as_path))?;
    let mut wanted = HashSet::new();
    for input in &pbfs {
        let t = Instant::now();
        let q = planetore_sources::wikidata::qids(input)?;
        log::info!(
            "{}: {} wikidata items with a name ({:.1}s)",
            input.display(),
            q.len(),
            t.elapsed().as_secs_f64()
        );
        wanted.extend(q);
    }
    let mut have = if output.exists() {
        Translations::load(&output)?
    } else {
        Translations::default()
    };
    let oldest = args
        .max_age
        .map(|a| now_ms().saturating_sub(a.as_millis().min(i64::MAX as u128) as i64));
    let (mut todo, mut stale) = (Vec::new(), 0usize);
    for q in wanted {
        match (have.time(q), oldest) {
            (None, _) => todo.push(q),
            (Some(t), Some(o)) if t < o => {
                todo.push(q);
                stale += 1;
            }
            _ => {}
        }
    }
    // Oldest first, so `--limit` can refresh a bit at a time; ties by QID
    todo.sort_unstable_by_key(|&q| (have.time(q).unwrap_or(i64::MIN), q));
    if let Some(n) = args.limit {
        todo.truncate(n);
    }
    log::info!(
        "{} items already in {} ({stale} older than --max-age), fetching {}",
        have.len(),
        output.display(),
        todo.len()
    );
    let mut fetched = 0;
    let mut last_save = Instant::now();
    for chunk in todo.chunks(args.batch as usize) {
        let t = Instant::now();
        let got = query(&args.endpoint, chunk)?;
        let now = now_ms();
        let mut labels = 0;
        // Record QIDs without translations as empty so they are not fetched again (as Planetiler)
        for &q in chunk {
            let names = got.get(&q).cloned().unwrap_or_default();
            labels += names.len();
            have.insert(q, names, now);
        }
        fetched += chunk.len();
        log::info!(
            "{fetched}/{} items, {labels} names in the last {} ({:.1}s)",
            todo.len(),
            chunk.len(),
            t.elapsed().as_secs_f64()
        );
        // Save periodically so an interrupted run keeps what it fetched
        if last_save.elapsed() > Duration::from_secs(60) {
            save(&have, &output)?;
            last_save = Instant::now();
        }
    }
    save(&have, &output)?;
    eprintln!("{} items -> {}", have.len(), output.display());
    Ok(())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Writes to a new temporary file and renames it, so no half-written file is left and no other
/// file is touched
fn save(t: &Translations, path: &Path) -> Result<()> {
    planetore_core::output::create_parent_dir(path)?;
    let (file, tmp) = planetore_core::paths::Temp::file_beside(path)?;
    let res = (|| -> Result<()> {
        let mut w = std::io::BufWriter::new(file);
        t.write(&mut w)?;
        w.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        planetore_core::paths::check_not_protected(path)?;
        tmp.persist(path)
    })();
    res.with_context(|| format!("write {}", path.display()))
}

/// Query for per-language labels of the QIDs (also follows redirects via `owl:sameAs`)
pub fn sparql(qids: &[u64]) -> String {
    let mut q = String::from("SELECT ?id ?label where { VALUES ?id {");
    for id in qids {
        q.push_str(&format!(" wd:Q{id}"));
    }
    q.push_str(" } ?id (owl:sameAs* / rdfs:label) ?label }");
    q
}

type Labels = std::collections::HashMap<u64, Vec<(String, String)>>;

fn query(endpoint: &str, qids: &[u64]) -> Result<Labels> {
    let client = crate::http::client()?;
    let body = sparql(qids);
    let out = crate::http::retry(5, || {
        let req = client
            .post(endpoint)
            .header(reqwest::header::ACCEPT, "application/sparql-results+json")
            .header(reqwest::header::CONTENT_TYPE, "application/sparql-query")
            .timeout(std::time::Duration::from_secs(600))
            .body(body.clone());
        let r = crate::http::send(endpoint, req)?;
        r.bytes()
            .map_err(|e| crate::http::request_failure(endpoint, e))
    })
    .context("query Wikidata")?;
    parse(&out)
}

/// Parses a SPARQL JSON result
pub fn parse(body: &[u8]) -> Result<Labels> {
    let v: serde_json::Value =
        serde_json::from_slice(body).context("the Wikidata answer is not JSON")?;
    let rows = v
        .pointer("/results/bindings")
        .and_then(|b| b.as_array())
        .context("the Wikidata answer has no results.bindings")?;
    let mut out = Labels::new();
    for row in rows {
        let id = row.pointer("/id/value").and_then(|s| s.as_str());
        let label = row.get("label");
        let lang = label
            .and_then(|l| l.get("xml:lang"))
            .and_then(|s| s.as_str());
        let value = label.and_then(|l| l.get("value")).and_then(|s| s.as_str());
        let (Some(id), Some(lang), Some(value)) = (id, lang, value) else {
            continue;
        };
        let Some(q) = id
            .rsplit('/')
            .next()
            .and_then(planetore_core::wikidata::parse_qid)
        else {
            continue;
        };
        let names = out.entry(q).or_default();
        // If a redirect target has a label in the same language, the first one wins
        if !names.iter().any(|(l, _)| l == lang) {
            names.push((lang.to_string(), value.to_string()));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages() {
        assert_eq!(parse_age("30d"), Ok(Duration::from_secs(30 * 86400)));
        assert_eq!(parse_age("12h"), Ok(Duration::from_secs(12 * 3600)));
        assert_eq!(parse_age("2w"), Ok(Duration::from_secs(14 * 86400)));
        assert_eq!(parse_age("7"), Ok(Duration::from_secs(7 * 86400)));
        assert!(parse_age("d").is_err());
        assert!(parse_age("3y").is_err());
    }

    #[test]
    fn builds_the_query_and_reads_the_answer() {
        assert_eq!(
            sparql(&[1490, 36547]),
            "SELECT ?id ?label where { VALUES ?id { wd:Q1490 wd:Q36547 } ?id (owl:sameAs* / rdfs:label) ?label }"
        );
        let body = r#"{"head":{"vars":["id","label"]},"results":{"bindings":[
            {"id":{"type":"uri","value":"http://www.wikidata.org/entity/Q1490"},"label":{"xml:lang":"en","type":"literal","value":"Tokyo"}},
            {"id":{"type":"uri","value":"http://www.wikidata.org/entity/Q1490"},"label":{"xml:lang":"de","type":"literal","value":"Tokio"}},
            {"id":{"type":"uri","value":"http://www.wikidata.org/entity/Q1490"},"label":{"xml:lang":"en","type":"literal","value":"Tokyo (redirect)"}},
            {"id":{"type":"uri","value":"http://www.wikidata.org/entity/Q36547"},"label":{"xml:lang":"en","type":"literal","value":"Sapporo"}}
        ]}}"#;
        let got = parse(body.as_bytes()).unwrap();
        assert_eq!(
            got[&1490],
            vec![("en".into(), "Tokyo".into()), ("de".into(), "Tokio".into())]
        );
        assert_eq!(got[&36547], vec![("en".into(), "Sapporo".into())]);
        assert!(parse(b"<html>").is_err());
    }

    /// Local stand-in for the SPARQL endpoint: returns English labels only for even QIDs and
    /// counts the queries received
    fn fake_endpoint() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/sparql", listener.local_addr().unwrap());
        let count = std::sync::Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut r = BufReader::new(stream.try_clone().unwrap());
                let mut len = 0usize;
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    let l = line.to_ascii_lowercase();
                    if let Some(v) = l.strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; len];
                r.read_exact(&mut body).unwrap();
                seen.fetch_add(1, Ordering::SeqCst);
                let body = String::from_utf8(body).unwrap();
                let rows: Vec<String> = body
                    .split_whitespace()
                    .filter_map(|w| w.strip_prefix("wd:Q"))
                    .filter_map(|n| n.parse::<u64>().ok())
                    .filter(|q| q % 2 == 0)
                    .map(|q| {
                        format!(
                            r#"{{"id":{{"value":"http://www.wikidata.org/entity/Q{q}"}},"label":{{"xml:lang":"en","value":"L{q}"}}}}"#
                        )
                    })
                    .collect();
                let json = format!(r#"{{"results":{{"bindings":[{}]}}}}"#, rows.join(","));
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/sparql-results+json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                    json.len()
                );
            }
        });
        (url, count)
    }

    #[test]
    fn fetches_only_what_is_missing_or_old() {
        use std::sync::atomic::Ordering;
        let (endpoint, count) = fake_endpoint();
        let pbf = PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/sapporo.osm.pbf"
        ));
        let wanted = planetore_sources::wikidata::qids(&pbf).unwrap();
        assert!(wanted.len() > 20, "{}", wanted.len());
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("sub/wd.json");
        let args = |max_age: Option<Duration>, limit: Option<usize>| WikidataArgs {
            inputs: vec![pbf.clone()],
            output: Some(out.clone()),
            sources: vec![],
            args: vec![],
            batch: 7,
            endpoint: endpoint.clone(),
            max_age,
            limit,
        };

        // Fetch up to the limit (2 queries of 7)
        run(args(None, Some(10))).unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 2);
        assert_eq!(Translations::load(&out).unwrap().len(), 10);

        // Fetch the rest; QIDs without translations (odd ones) are stored empty
        run(args(None, None)).unwrap();
        let t = Translations::load(&out).unwrap();
        assert_eq!(t.len(), wanted.len());
        for &q in &wanted {
            let want = (q % 2 == 0).then(|| format!("L{q}"));
            assert_eq!(t.get(q, "en"), want.as_deref(), "Q{q}");
        }
        // Only the output is left; a file named like an old temp file is not touched
        assert_eq!(
            std::fs::read_dir(dir.path().join("sub")).unwrap().count(),
            1
        );
        std::fs::write(dir.path().join("sub/wd.tmp"), "keep").unwrap();
        run(args(Some(Duration::ZERO), Some(1))).unwrap();
        assert_eq!(
            std::fs::read(dir.path().join("sub/wd.tmp")).unwrap(),
            b"keep"
        );
        std::fs::remove_file(dir.path().join("sub/wd.tmp")).unwrap();

        // Nothing to query when everything is present
        let before = count.load(Ordering::SeqCst);
        run(args(None, None)).unwrap();
        assert_eq!(count.load(Ordering::SeqCst), before);

        // Entries older than --max-age are refetched (up to --limit, oldest first)
        run(args(Some(Duration::ZERO), Some(3))).unwrap();
        assert_eq!(count.load(Ordering::SeqCst), before + 1);
        assert_eq!(Translations::load(&out).unwrap().len(), wanted.len());
    }

    #[test]
    fn reports_a_failing_endpoint() {
        // A port nobody listens on
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let e = query(&format!("http://127.0.0.1:{port}/sparql"), &[1]).unwrap_err();
        assert!(format!("{e:#}").contains("query Wikidata"), "{e:#}");
    }
}
