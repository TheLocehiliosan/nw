use crate::db::{Db, DumpIdentity};
use crate::dump::{open_dump_reader, parse_dump, DumpPage};
use crate::paths::{data_dir, db_path, dump_path};
use crate::wikitext::{self, normalize_title};
use anyhow::{bail, Context, Result};
use indicatif::{ProgressBar, ProgressStyle};
use reqwest::blocking::Client;
use reqwest::header::{CONTENT_LENGTH, ETAG, LAST_MODIFIED};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use tempfile::TempDir;

pub const DUMP_URL: &str = "https://archive.alt.org/nethackwiki/nethackwiki_current.xml.gz";
const USER_AGENT: &str =
    "nw/0.1 (NetHackWiki terminal reader; +https://github.com/TheLocehiliosan/nw)";

const NS_MAIN: i32 = 0;
const NS_TEMPLATE: i32 = 10;
const NS_MODULE: i32 = 828;

pub struct UpdateOptions {
    pub data_dir: Option<PathBuf>,
    pub force: bool,
    pub local_dump: Option<PathBuf>,
}

pub fn run_update(opts: UpdateOptions) -> Result<()> {
    let dir = data_dir(opts.data_dir.as_ref());
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let db_file = db_path(opts.data_dir.as_ref());
    let dump_file = dump_path(opts.data_dir.as_ref());

    let client = Client::builder()
        .user_agent(USER_AGENT)
        .timeout(Duration::from_secs(600))
        .build()?;

    let existing_identity = if db_file.is_file() {
        Db::open_readonly(&db_file)
            .ok()
            .and_then(|db| db.dump_identity().ok())
    } else {
        None
    };

    let identity = if let Some(local) = &opts.local_dump {
        eprintln!("Using local dump {}", local.display());
        DumpIdentity::default()
    } else {
        let remote = probe_remote(&client)?;
        if !opts.force {
            if let Some(existing) = &existing_identity {
                if identities_match(existing, &remote) && db_file.is_file() {
                    eprintln!("Local wiki is up to date (remote dump unchanged).");
                    return Ok(());
                }
            }
        }
        eprintln!("Downloading {DUMP_URL} …");
        download_dump(&client, &dump_file)?;
        let mut id = remote;
        if id.content_length.is_none() {
            if let Ok(meta) = fs::metadata(&dump_file) {
                id.content_length = Some(meta.len());
            }
        }
        id
    };

    let source = opts.local_dump.as_deref().unwrap_or(&dump_file);
    eprintln!("Building database…");
    let started = Instant::now();
    build_database(source, &db_file, &identity)?;

    if opts.local_dump.is_none() && dump_file.exists() {
        let _ = fs::remove_file(&dump_file);
    }

    eprintln!(
        "Done in {:.1}s. Database: {}",
        started.elapsed().as_secs_f64(),
        db_file.display()
    );
    Ok(())
}

fn identities_match(a: &DumpIdentity, b: &DumpIdentity) -> bool {
    if let (Some(ae), Some(be)) = (&a.etag, &b.etag) {
        return ae == be;
    }
    if let (Some(am), Some(bm)) = (&a.last_modified, &b.last_modified) {
        return am == bm;
    }
    if let (Some(al), Some(bl)) = (a.content_length, b.content_length) {
        return al == bl;
    }
    false
}

fn probe_remote(client: &Client) -> Result<DumpIdentity> {
    match client.head(DUMP_URL).send() {
        Ok(resp) if resp.status().is_success() => Ok(DumpIdentity {
            etag: header_str(&resp, ETAG),
            last_modified: header_str(&resp, LAST_MODIFIED),
            content_length: header_str(&resp, CONTENT_LENGTH).and_then(|s| s.parse().ok()),
        }),
        Ok(resp) => {
            eprintln!(
                "Warning: HEAD {} returned {}; will download if needed.",
                DUMP_URL,
                resp.status()
            );
            Ok(DumpIdentity::default())
        }
        Err(err) => {
            eprintln!("Warning: HEAD failed ({err}); will download if needed.");
            Ok(DumpIdentity::default())
        }
    }
}

fn header_str(resp: &reqwest::blocking::Response, key: reqwest::header::HeaderName) -> Option<String> {
    resp.headers()
        .get(key)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
}

fn download_dump(client: &Client, dest: &Path) -> Result<()> {
    let mut resp = client.get(DUMP_URL).send().context("GET dump URL")?;
    if !resp.status().is_success() {
        bail!("Download failed: HTTP {}", resp.status());
    }

    let total = resp
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());

    let pb = ProgressBar::new(total.unwrap_or(0));
    pb.set_style(
        ProgressStyle::with_template(
            "{elapsed_precise}  [{bar:40}]  {bytes}/{total_bytes}  {bytes_per_sec}",
        )
        .unwrap()
        .progress_chars("=>-"),
    );

    let tmp = dest.with_extension("xml.gz.partial");
    let mut file = File::create(&tmp).with_context(|| format!("create {}", tmp.display()))?;
    let mut downloaded = 0u64;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = resp.read(&mut buf)?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        downloaded += n as u64;
        if let Some(t) = total {
            pb.set_length(t);
        } else {
            pb.set_length(downloaded);
        }
        pb.set_position(downloaded);
    }
    file.flush()?;
    drop(file);
    fs::rename(&tmp, dest).with_context(|| format!("rename to {}", dest.display()))?;
    pb.finish_and_clear();
    eprintln!(
        "Downloaded {:.1} MiB",
        downloaded as f64 / (1024.0 * 1024.0)
    );
    Ok(())
}

fn build_database(source: &Path, dest: &Path, identity: &DumpIdentity) -> Result<()> {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    let tmp_dir = TempDir::new_in(parent).context("create staging directory")?;
    let staged = tmp_dir.path().join("wiki.sqlite3");

    let db = Db::open_readwrite(&staged)?;
    Db::create_schema(db.connection())?;
    db.connection().execute_batch(
        "PRAGMA journal_mode = MEMORY;
         PRAGMA synchronous = OFF;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -262144;",
    )?;

    let mut template_usage: HashMap<String, i64> = HashMap::new();
    let mut ns_counts: HashMap<i32, i64> = HashMap::new();
    let mut module_hits = 0i64;
    let mut template_count = 0u64;
    let mut non_english_titles = 0i64;
    let mut templates: HashMap<String, String> = HashMap::new();
    let mut mains: Vec<DumpPage> = Vec::new();

    // Single progress line — no spinner + bar fighting each other.
    let pb = ProgressBar::new_spinner();
    pb.set_style(
        ProgressStyle::with_template("{elapsed_precise}  {msg}")
            .unwrap(),
    );
    pb.set_message("Reading dump…");

    db.connection().execute_batch("BEGIN")?;
    let reader = open_dump_reader(source)?;
    let started = Instant::now();
    let mut last_ui = Instant::now();

    let stats = parse_dump(reader, |page| {
        *ns_counts.entry(page.namespace).or_insert(0) += 1;

        if looks_non_english(&page.title) {
            non_english_titles += 1;
        }

        let is_module = page.namespace == NS_MODULE || page.title.starts_with("Module:");
        if is_module || wikitext::mentions_lua_module(&page.text) {
            module_hits += 1;
        }

        // Only scan pages we care about for template-usage audits.
        if page.namespace == NS_MAIN || page.namespace == NS_TEMPLATE {
            for name in wikitext::collect_template_names(&page.text) {
                *template_usage.entry(name).or_insert(0) += 1;
            }
        }

        if is_module {
            db.insert_page(
                &page.title,
                page.namespace,
                page.redirect_to.as_deref(),
                false,
                &page.revision_id,
                &page.timestamp,
                Some(&page.text),
                None,
            )?;
        } else if page.namespace == NS_TEMPLATE {
            template_count += 1;
            let key = page
                .title
                .strip_prefix("Template:")
                .unwrap_or(&page.title);
            let key = normalize_title(key).to_ascii_lowercase();
            let body = page.text.clone();
            // Titles that only differ by case share a key (Monsym/oracle vs
            // Monsym/Oracle). Prefer a concrete body over a #REDIRECT stub.
            match templates.get(&key) {
                Some(existing)
                    if wikitext::parse_redirect(existing).is_none()
                        && wikitext::parse_redirect(&body).is_some() =>
                {
                    // keep existing non-redirect body
                }
                _ => {
                    templates.insert(key, body);
                }
            }
            db.insert_page(
                &page.title,
                page.namespace,
                page.redirect_to.as_deref(),
                false,
                &page.revision_id,
                &page.timestamp,
                Some(&page.text),
                None,
            )?;
        } else if page.namespace == NS_MAIN {
            mains.push(page);
        }

        if last_ui.elapsed() >= Duration::from_millis(100) {
            pb.set_message(format!(
                "read {} pages ({} articles buffered, {template_count} templates)",
                ns_counts.values().sum::<i64>(),
                mains.len()
            ));
            last_ui = Instant::now();
        }
        Ok(())
    })?;

    pb.set_message(format!(
        "Rendering {} articles with {} templates…",
        mains.len(),
        templates.len()
    ));
    let mut main_count = 0u64;
    let render_started = Instant::now();
    // Aggregate unresolved ttymap legend RHSes: (kind, rhs) -> (count, example_page, example_key)
    let mut legend_miss_agg: HashMap<(String, String), (i64, String, String)> = HashMap::new();
    for page in mains {
        let browsable = !looks_non_english(&page.title);
        let body = if page.redirect_to.is_some() {
            None
        } else if browsable {
            // Title in the bar so a hang names the offending article.
            pb.set_message(format!("render {main_count}… {}", page.title));
            let mut misses = Vec::new();
            let doc = wikitext::render_fast_diag(
                &page.text,
                &templates,
                Some(&page.title),
                Some(&mut misses),
            );
            for miss in misses {
                let entry = legend_miss_agg
                    .entry((miss.kind, miss.rhs))
                    .or_insert((0, miss.page.clone(), miss.key.clone()));
                entry.0 += 1;
            }
            Some(doc)
        } else {
            None
        };
        db.insert_page(
            &page.title,
            page.namespace,
            page.redirect_to.as_deref(),
            browsable,
            &page.revision_id,
            &page.timestamp,
            None,
            body.as_ref(),
        )?;
        main_count += 1;
        if last_ui.elapsed() >= Duration::from_millis(100) {
            let rate = main_count as f64 / render_started.elapsed().as_secs_f64().max(0.001);
            pb.set_message(format!(
                "render {main_count} articles ({rate:.0}/s)"
            ));
            last_ui = Instant::now();
        }
    }
    let _ = started;

    let mut usage: Vec<(String, i64)> = template_usage.into_iter().collect();
    usage.sort_by_key(|a| std::cmp::Reverse(a.1));
    db.upsert_template_usage(&usage)?;

    let mut miss_rows: Vec<(String, String, String, String, i64)> = legend_miss_agg
        .into_iter()
        .map(|((kind, rhs), (count, page, key))| (kind, rhs, page, key, count))
        .collect();
    miss_rows.sort_by(|a, b| b.4.cmp(&a.4).then_with(|| a.0.cmp(&b.0)));
    let miss_total: i64 = miss_rows.iter().map(|r| r.4).sum();
    db.upsert_ttymap_legend_misses(&miss_rows)?;
    db.set_meta("ttymap_legend_misses", &miss_total.to_string())?;
    if miss_total > 0 {
        eprintln!(
            "Ttymap legend: {miss_total} unresolved RHS(es) across {} distinct patterns (nw audit ttymap).",
            miss_rows.len()
        );
    }

    for (ns, count) in &ns_counts {
        db.set_meta(&format!("ns_count_{ns}"), &count.to_string())?;
    }
    db.set_meta("module_hits", &module_hits.to_string())?;
    db.set_meta("non_english_title_guesses", &non_english_titles.to_string())?;
    db.set_meta("dump_pages_total", &stats.pages.to_string())?;
    db.store_dump_identity(identity)?;
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    db.set_meta("imported_at", &now.to_string())?;
    db.set_meta("source", DUMP_URL)?;
    db.set_meta("latest_revision_timestamp", &stats.latest_timestamp)?;
    db.set_meta("articles", &db.article_count()?.to_string())?;
    db.set_meta("templates_loaded", &template_count.to_string())?;
    db.set_meta("render_mode", "shallow+lookups")?;

    db.connection().execute_batch("COMMIT")?;
    pb.finish_and_clear();
    eprintln!(
        "Indexed {main_count} articles and {template_count} templates from {} dump pages.",
        stats.pages
    );

    drop(db);

    if dest.exists() {
        let backup = dest.with_extension("sqlite3.bak");
        let _ = fs::remove_file(&backup);
        fs::rename(dest, &backup).ok();
        if let Err(err) = fs::rename(&staged, dest) {
            let _ = fs::rename(&backup, dest);
            return Err(err).with_context(|| format!("install {}", dest.display()));
        }
        let _ = fs::remove_file(&backup);
    } else {
        fs::rename(&staged, dest).with_context(|| format!("install {}", dest.display()))?;
    }

    Ok(())
}

/// Heuristic: titles with language-code prefix like "Fr:", "De:", or non-ASCII scripts.
fn looks_non_english(title: &str) -> bool {
    const LANG_PREFIXES: &[&str] = &[
        "Fr:", "De:", "Es:", "It:", "Pl:", "Ru:", "Ja:", "Zh:", "Ko:", "Pt:", "Nl:", "Cs:", "Hu:",
        "Fi:", "Sv:", "No:", "Da:", "Tr:", "Uk:", "He:", "Ar:",
    ];
    for p in LANG_PREFIXES {
        if title.starts_with(p) {
            return true;
        }
    }
    let non_ascii = title.chars().filter(|c| !c.is_ascii()).count();
    non_ascii > 0 && non_ascii * 2 >= title.chars().count()
}
