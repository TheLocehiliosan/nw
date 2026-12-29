use crate::db::Db;
use crate::document::{Block, Document, Span};
use crate::paths::db_path;
use anyhow::Result;
use std::collections::HashMap;
use std::path::PathBuf;

pub enum AuditKind {
    Namespaces,
    Templates,
    Modules,
    Ttymap,
    /// Leftover `[[` / `]]` in rendered article bodies.
    Brackets,
}

pub fn run_audit(kind: AuditKind, data_dir: Option<PathBuf>) -> Result<()> {
    let path = db_path(data_dir.as_ref());
    let db = Db::open_readonly(&path)?;

    match kind {
        AuditKind::Namespaces => audit_namespaces(&db)?,
        AuditKind::Templates => audit_templates(&db)?,
        AuditKind::Modules => audit_modules(&db)?,
        AuditKind::Ttymap => audit_ttymap(&db)?,
        AuditKind::Brackets => audit_brackets(&db)?,
    }
    Ok(())
}

fn audit_namespaces(db: &Db) -> Result<()> {
    println!("Namespace counts (from dump ingest metadata)\n");
    println!("{:>6}  {:>10}  NOTES", "NS", "PAGES");
    println!("{}", "-".repeat(50));

    // Prefer meta ns_count_* written during update (full dump), fall back to DB rows.
    let mut metas = Vec::new();
    {
        let mut stmt = db
            .connection()
            .prepare("SELECT key, value FROM meta WHERE key LIKE 'ns_count_%' ORDER BY key")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            metas.push(row?);
        }
    }

    if !metas.is_empty() {
        let mut parsed: Vec<(i32, i64)> = metas
            .into_iter()
            .filter_map(|(k, v)| {
                let ns = k.strip_prefix("ns_count_")?.parse().ok()?;
                let count = v.parse().ok()?;
                Some((ns, count))
            })
            .collect();
        parsed.sort_by_key(|a| std::cmp::Reverse(a.1));
        for (ns, count) in parsed {
            println!("{ns:>6}  {count:>10}  {}", ns_note(ns));
        }
    } else {
        for (ns, count) in db.namespace_counts()? {
            println!("{ns:>6}  {count:>10}  {}", ns_note(ns));
        }
    }

    if let Some(v) = db.get_meta("non_english_title_guesses")? {
        println!("\nHeuristic non-English title guesses: {v}");
    }
    if let Some(v) = db.get_meta("dump_pages_total")? {
        println!("Total pages in dump: {v}");
    }
    if let Some(v) = db.get_meta("articles")? {
        println!("Browsable main articles in DB: {v}");
    }
    println!(
        "\nProvisional policy: browse Main (ns 0), ingest Template (ns 10) hidden, drop obvious non-English."
    );
    Ok(())
}

fn ns_note(ns: i32) -> &'static str {
    match ns {
        0 => "Main",
        1 => "Talk",
        2 => "User",
        3 => "User talk",
        4 => "Project",
        5 => "Project talk",
        6 => "File",
        7 => "File talk",
        8 => "MediaWiki",
        9 => "MediaWiki talk",
        10 => "Template",
        11 => "Template talk",
        12 => "Help",
        13 => "Help talk",
        14 => "Category",
        15 => "Category talk",
        100 => "Custom (NetHackWiki?)",
        828 => "Module (Scribunto)",
        829 => "Module talk",
        _ => "",
    }
}

fn audit_templates(db: &Db) -> Result<()> {
    println!("Top templates by usage (across dump pages)\n");
    println!("{:>8}  TEMPLATE", "COUNT");
    println!("{}", "-".repeat(60));
    for (name, count) in db.top_templates(80)? {
        println!("{count:>8}  {name}");
    }
    if let Some(v) = db.get_meta("templates_loaded")? {
        println!("\nTemplate pages loaded for expansion: {v}");
    }
    println!(
        "\nNext step: pick high-count / infobox-like templates and iterate presentation rules."
    );
    Ok(())
}

fn audit_ttymap(db: &Db) -> Result<()> {
    println!("Unresolved ttymap / replacechars legend RHSes\n");
    println!("(Collected at `nw update`. Group by kind, then teach the renderer.)\n");
    let rows = db.ttymap_legend_misses()?;
    if rows.is_empty() {
        if db.get_meta("ttymap_legend_misses")?.as_deref() == Some("0") {
            println!("None — every legend RHS resolved.");
        } else {
            println!("No miss table yet. Run `nw update --force` to collect.");
        }
        return Ok(());
    }
    println!(
        "{:>6}  {:<16}  {:<28}  KEY=RHS",
        "COUNT", "KIND", "EXAMPLE PAGE"
    );
    println!("{}", "-".repeat(100));
    let mut by_kind: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
    for (kind, rhs, page, key, count) in &rows {
        *by_kind.entry(kind.clone()).or_insert(0) += count;
        let rhs_short = if rhs.chars().count() > 48 {
            format!("{}…", rhs.chars().take(47).collect::<String>())
        } else {
            rhs.clone()
        };
        println!(
            "{count:>6}  {kind:<16}  {page:<28}  {key}={rhs_short}"
        );
    }
    println!("\nBy kind:");
    let mut kinds: Vec<_> = by_kind.into_iter().collect();
    kinds.sort_by_key(|(_, c)| std::cmp::Reverse(*c));
    for (kind, count) in kinds {
        println!("  {count:>6}  {kind}");
    }
    if let Some(v) = db.get_meta("ttymap_legend_misses")? {
        println!("\nTotal unresolved legend entries: {v}");
    }
    println!(
        "\nNext: implement glyph handlers for the top kinds (see ttymap_entry_glyphs), re-update, re-audit."
    );
    Ok(())
}

fn audit_modules(db: &Db) -> Result<()> {
    println!("Scribunto / Module: evidence\n");
    if let Some(v) = db.get_meta("module_hits")? {
        println!("Module-related hits during ingest: {v}");
    }
    let mentions = db.count_module_mentions()?;
    println!("Pages in DB mentioning #invoke or Module:: {mentions}");
    let samples = db.sample_module_pages(30)?;
    if samples.is_empty() {
        println!("\nNo Module: pages or #invoke mentions stored in the DB.");
        println!("Lua runtime decision can stay deferred if the live dump agrees.");
    } else {
        println!("\nSample titles:");
        for t in samples {
            println!("  - {t}");
        }
        println!("\nReview these before deciding on a Lua runtime.");
    }
    Ok(())
}

/// One leftover-bracket hit in a rendered article.
#[derive(Debug)]
struct BracketHit {
    kind: String,
    block: String,
    snippet: String,
}

fn audit_brackets(db: &Db) -> Result<()> {
    println!("Leftover wiki-link brackets in rendered articles\n");
    println!(
        "(Scans browsable body_json for Text/Code still containing [[ or ]].)\n"
    );

    let mut stmt = db.connection().prepare(
        "SELECT title, body_json FROM pages
         WHERE browsable = 1
           AND body_json IS NOT NULL
           AND (plain_text LIKE '%]]%' OR plain_text LIKE '%[[%')
         ORDER BY title",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;

    // (kind, snippet) -> (count, example_page, block)
    let mut patterns: HashMap<(String, String), (i64, String, String)> = HashMap::new();
    let mut by_kind: HashMap<String, i64> = HashMap::new();
    let mut pages_hit = 0i64;
    let mut hit_total = 0i64;

    for row in rows {
        let (title, json) = row?;
        let doc: Document = match serde_json::from_str(&json) {
            Ok(d) => d,
            Err(_) => continue,
        };
        let mut page_hits = Vec::new();
        collect_bracket_hits(&doc, &mut page_hits);
        if page_hits.is_empty() {
            continue;
        }
        pages_hit += 1;
        for hit in page_hits {
            hit_total += 1;
            *by_kind.entry(hit.kind.clone()).or_insert(0) += 1;
            let key = (hit.kind.clone(), hit.snippet.clone());
            let entry = patterns.entry(key).or_insert((0, title.clone(), hit.block.clone()));
            entry.0 += 1;
        }
    }

    if hit_total == 0 {
        println!("None — no leftover [[ / ]] in browsable rendered text.");
        return Ok(());
    }

    let mut ranked: Vec<_> = patterns.into_iter().collect();
    ranked.sort_by(|a, b| {
        b.1 .0
            .cmp(&a.1 .0)
            .then_with(|| a.0 .0.cmp(&b.0 .0))
            .then_with(|| a.0 .1.cmp(&b.0 .1))
    });

    println!(
        "{:>6}  {:<18}  {:<28}  SNIPPET",
        "COUNT", "KIND", "EXAMPLE PAGE"
    );
    println!("{}", "-".repeat(100));
    for ((kind, snippet), (count, page, _block)) in ranked.iter().take(80) {
        let snip = if snippet.chars().count() > 52 {
            format!("{}…", snippet.chars().take(51).collect::<String>())
        } else {
            snippet.clone()
        };
        println!("{count:>6}  {kind:<18}  {page:<28}  {snip}");
    }
    if ranked.len() > 80 {
        println!("  … {} more distinct snippets omitted", ranked.len() - 80);
    }

    println!("\nBy kind:");
    let mut kinds: Vec<_> = by_kind.into_iter().collect();
    kinds.sort_by_key(|(_, c)| std::cmp::Reverse(*c));
    let mut actionable = 0i64;
    for (kind, count) in &kinds {
        let benign = matches!(kind.as_str(), "code" | "key_literal");
        if !benign {
            actionable += count;
        }
        println!(
            "  {count:>6}  {kind}  — {}{}",
            bracket_kind_note(kind),
            if benign { " (benign)" } else { "" }
        );
    }
    println!("\nPages with at least one hit: {pages_hit}");
    println!("Total leftover-bracket spans: {hit_total}");
    println!("Actionable (excluding code / key_literal): {actionable}");
    println!(
        "\nNext: fix the top actionable kinds, then `nw update --force` and re-run\n\
         `nw audit brackets`."
    );
    Ok(())
}

fn bracket_kind_note(kind: &str) -> &'static str {
    match kind {
        "torn_after_color" => "colored glyph then leaked ]] (msl/link split)",
        "orphan_close" => "]] with no matching [[ (often File:/Image: remnant)",
        "unclosed_open" => "[[ without ]] (truncated / split link)",
        "raw_markup" => "both [[ and ]] still visible as text",
        "key_literal" => "intentional [ key / [[]] display",
        "code" => "pre/code / programming ]] indexing",
        _ => "uncategorized",
    }
}

fn collect_bracket_hits(doc: &Document, out: &mut Vec<BracketHit>) {
    for block in &doc.blocks {
        match block {
            Block::Heading { spans, .. } | Block::Paragraph { spans } => {
                scan_span_list(spans, "paragraph", out);
            }
            Block::Pre { lines } => {
                for line in lines {
                    scan_span_list(line, "pre", out);
                }
            }
            Block::List { items, .. } => {
                for item in items {
                    scan_span_list(item, "list", out);
                }
            }
            Block::DefList { items } => {
                for (term, def) in items {
                    scan_span_list(term, "def", out);
                    scan_span_list(def, "def", out);
                }
            }
            Block::Table { rows } => {
                for row in rows {
                    for cell in &row.cells {
                        scan_span_list(&cell.spans, "table", out);
                    }
                }
            }
            Block::Callout { title, body, .. } => {
                scan_span_list(title, "callout", out);
                scan_span_list(body, "callout", out);
            }
            Block::Notice { text } => {
                if text.contains("]]") || text.contains("[[") {
                    out.push(BracketHit {
                        kind: classify_bracket_text(text, "notice"),
                        block: "notice".into(),
                        snippet: compact_snippet(text),
                    });
                }
            }
            Block::TtyMap { .. } | Block::Rule | Block::Empty => {}
        }
    }
}

fn scan_span_list(spans: &[Span], block: &str, out: &mut Vec<BracketHit>) {
    for (i, span) in spans.iter().enumerate() {
        match span {
            Span::Text(t) => {
                if !(t.contains("]]") || t.contains("[[")) {
                    continue;
                }
                let mut kind = classify_bracket_text(t, block);
                // Classic msl/table tear: Colored glyph immediately before leaked `]]`.
                if kind != "code"
                    && kind != "key_literal"
                    && t.contains("]]")
                    && !t.contains("[[")
                    && i > 0
                    && matches!(&spans[i - 1], Span::Colored { .. })
                {
                    kind = "torn_after_color".into();
                }
                out.push(BracketHit {
                    kind,
                    block: block.into(),
                    snippet: compact_snippet(t),
                });
            }
            Span::Code(t) => {
                if t.contains("]]") || t.contains("[[") {
                    out.push(BracketHit {
                        kind: "code".into(),
                        block: block.into(),
                        snippet: compact_snippet(t),
                    });
                }
            }
            Span::Bold(inner) | Span::Italic(inner) | Span::Colored { inner, .. } => {
                scan_span_list(inner, block, out);
            }
            // Link labels are intentional display text; only flag if brackets leaked inside.
            Span::Link { text, .. } => scan_span_list(text, block, out),
        }
    }
}

fn classify_bracket_text(text: &str, _block: &str) -> String {
    let t = text.trim();
    // Programming / des-file samples (often inside <pre>), not wiki remnants.
    if looks_like_code(t) {
        return "code".into();
    }
    // NetHack `[` command / armor inventory key often written as [[] .
    if t.contains("[[]")
        || t == "[["
        || (t.ends_with("[[") && !t.contains("]]") && t.chars().count() <= 3)
    {
        return "key_literal".into();
    }
    let has_open = t.contains("[[");
    let has_close = t.contains("]]");
    match (has_open, has_close) {
        (true, true) => "raw_markup".into(),
        (true, false) => "unclosed_open".into(),
        (false, true) => "orphan_close".into(),
        (false, false) => "other".into(),
    }
}

fn looks_like_code(t: &str) -> bool {
    t.contains("palette_map[")
        || t.contains("self.tiles[")
        || t.contains("self.palette[")
        || t.contains("FUNCTION name([")
        || (t.contains(" = ") && (t.contains("[i]") || t.contains("[x]") || t.contains("[row")))
}

fn compact_snippet(text: &str) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if flat.chars().count() > 72 {
        format!("{}…", flat.chars().take(71).collect::<String>())
    } else {
        flat
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{LinkTarget, TableCell, TableRow};

    #[test]
    fn classifies_torn_after_color_in_table() {
        let doc = Document {
            blocks: vec![Block::Table {
                rows: vec![TableRow {
                    is_header: false,
                    cells: vec![TableCell {
                        colspan: 1,
                        spans: vec![
                            Span::Colored {
                                color: "lightgray".into(),
                                inner: vec![Span::Text("@".into())],
                            },
                            Span::Text(" watchman]] x 4".into()),
                        ],
                    }],
                }],
            }],
        };
        let mut hits = Vec::new();
        collect_bracket_hits(&doc, &mut hits);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].kind, "torn_after_color");
    }

    #[test]
    fn intact_colored_link_is_clean() {
        let doc = Document {
            blocks: vec![Block::Paragraph {
                spans: vec![Span::Link {
                    text: vec![Span::Colored {
                        color: "lightgray".into(),
                        inner: vec![Span::Text("@".into())],
                    }],
                    target: LinkTarget::Wiki {
                        title: "watchman".into(),
                        section: None,
                    },
                }],
            }],
        };
        let mut hits = Vec::new();
        collect_bracket_hits(&doc, &mut hits);
        assert!(hits.is_empty(), "{hits:?}");
    }

    #[test]
    fn classifies_orphan_close_and_code() {
        assert_eq!(classify_bracket_text(". Running on Linux.]]", "paragraph"), "orphan_close");
        assert_eq!(
            classify_bracket_text("palette_map[self.palette[i]] = i", "pre"),
            "code"
        );
        assert_eq!(classify_bracket_text("Press [[] to see", "paragraph"), "key_literal");
    }
}
