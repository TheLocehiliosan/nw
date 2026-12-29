use crate::document::Document;
use crate::wikitext::normalize_title;
use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;

pub const SCHEMA_VERSION: &str = "2";
pub const APP_ID: i32 = 0x4E57_0001; // NW..

pub struct Db {
    conn: Connection,
}

#[derive(Debug, Clone)]
pub struct PageRow {
    pub id: i64,
    pub title: String,
    #[allow(dead_code)]
    pub namespace: i32,
    pub redirect_to: Option<String>,
    #[allow(dead_code)]
    pub browsable: bool,
    pub body_json: Option<String>,
    pub plain_text: Option<String>,
    pub raw_text: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub title: String,
    pub snippet: String,
}

#[derive(Debug, Clone, Default)]
pub struct DumpIdentity {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub content_length: Option<u64>,
}

/// Unresolved ttymap legend row: (kind, rhs, example_page, example_key, count).
pub type TtymapLegendMissRow = (String, String, String, String, i64);

impl Db {
    pub fn open_readonly(path: &Path) -> Result<Self> {
        if !path.is_file() {
            bail!(
                "No offline wiki at {}. Run `nw update` first.",
                path.display()
            );
        }
        let conn = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .with_context(|| format!("open {}", path.display()))?;
        let db = Self { conn };
        db.check()?;
        Ok(db)
    }

    pub fn open_readwrite(path: &Path) -> Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        Ok(Self { conn })
    }

    pub fn create_schema(conn: &Connection) -> Result<()> {
        conn.pragma_update(None, "application_id", APP_ID)?;
        conn.pragma_update(None, "user_version", 1i32)?;
        conn.execute_batch(
            r#"
            CREATE TABLE meta (
                key TEXT PRIMARY KEY NOT NULL,
                value TEXT NOT NULL
            );
            CREATE TABLE pages (
                id INTEGER PRIMARY KEY,
                title TEXT NOT NULL,
                folded TEXT NOT NULL,
                namespace INTEGER NOT NULL,
                redirect_to TEXT,
                browsable INTEGER NOT NULL DEFAULT 1,
                revision_id TEXT,
                timestamp TEXT,
                raw_text TEXT,
                body_json TEXT,
                plain_text TEXT
            );
            CREATE UNIQUE INDEX pages_title ON pages(title);
            CREATE INDEX pages_folded ON pages(folded);
            CREATE INDEX pages_ns ON pages(namespace);
            CREATE INDEX pages_browsable ON pages(browsable);
            CREATE TABLE template_usage (
                template TEXT NOT NULL,
                count INTEGER NOT NULL,
                PRIMARY KEY (template)
            );
            CREATE TABLE ttymap_legend_misses (
                kind TEXT NOT NULL,
                rhs TEXT NOT NULL,
                example_page TEXT NOT NULL,
                example_key TEXT NOT NULL,
                count INTEGER NOT NULL,
                PRIMARY KEY (kind, rhs)
            );
            CREATE VIRTUAL TABLE pages_fts USING fts5(
                title,
                body,
                tokenize = 'unicode61 remove_diacritics 2'
            );
            "#,
        )?;
        Ok(())
    }

    fn check(&self) -> Result<()> {
        let app_id: i32 = self
            .conn
            .pragma_query_value(None, "application_id", |r| r.get(0))?;
        if app_id != APP_ID {
            bail!("Not an nw database (bad application_id)");
        }
        Ok(())
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO meta(key, value) VALUES(?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        self.conn
            .query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| {
                r.get(0)
            })
            .optional()
            .map_err(Into::into)
    }

    pub fn dump_identity(&self) -> Result<DumpIdentity> {
        Ok(DumpIdentity {
            etag: self.get_meta("dump_etag")?,
            last_modified: self.get_meta("dump_last_modified")?,
            content_length: self
                .get_meta("dump_content_length")?
                .and_then(|s| s.parse().ok()),
        })
    }

    pub fn store_dump_identity(&self, id: &DumpIdentity) -> Result<()> {
        if let Some(v) = &id.etag {
            self.set_meta("dump_etag", v)?;
        }
        if let Some(v) = &id.last_modified {
            self.set_meta("dump_last_modified", v)?;
        }
        if let Some(v) = id.content_length {
            self.set_meta("dump_content_length", &v.to_string())?;
        }
        self.set_meta("schema_version", SCHEMA_VERSION)?;
        Ok(())
    }

    pub fn insert_page(
        &self,
        title: &str,
        namespace: i32,
        redirect_to: Option<&str>,
        browsable: bool,
        revision_id: &str,
        timestamp: &str,
        raw_text: Option<&str>,
        body: Option<&Document>,
    ) -> Result<()> {
        let folded = normalize_title(title).to_lowercase();
        let body_json = body.map(serde_json::to_string).transpose()?;
        let plain = body.map(|d| d.plain_text());
        self.conn.execute(
            "INSERT INTO pages(
                title, folded, namespace, redirect_to, browsable,
                revision_id, timestamp, raw_text, body_json, plain_text
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                title,
                folded,
                namespace,
                redirect_to,
                browsable as i32,
                revision_id,
                timestamp,
                raw_text,
                body_json,
                plain,
            ],
        )?;
        // Index browsable article bodies for full-text search.
        if browsable && redirect_to.unwrap_or("").is_empty() {
            if let Some(plain) = plain.as_deref() {
                if !plain.is_empty() {
                    let rowid = self.conn.last_insert_rowid();
                    let body = fts_normalize(plain);
                    self.conn.execute(
                        "INSERT INTO pages_fts(rowid, title, body) VALUES (?1, ?2, ?3)",
                        params![rowid, title, body],
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Create / rebuild the FTS index if missing (for DBs built before schema v2).
    pub fn ensure_fts(&self) -> Result<()> {
        let has_fts: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type IN ('table','view') AND name = 'pages_fts'",
            [],
            |r| r.get(0),
        )?;
        if has_fts > 0 {
            return Ok(());
        }
        self.conn.execute_batch(
            r#"
            CREATE VIRTUAL TABLE pages_fts USING fts5(
                title,
                body,
                tokenize = 'unicode61 remove_diacritics 2'
            );
            "#,
        )?;
        self.rebuild_fts()?;
        self.set_meta("schema_version", SCHEMA_VERSION)?;
        Ok(())
    }

    pub fn rebuild_fts(&self) -> Result<()> {
        self.conn.execute("DELETE FROM pages_fts", [])?;
        let mut stmt = self.conn.prepare(
            "SELECT id, title, plain_text FROM pages
             WHERE browsable = 1
               AND (redirect_to IS NULL OR redirect_to = '')
               AND plain_text IS NOT NULL
               AND plain_text != ''",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        let mut insert = self
            .conn
            .prepare("INSERT INTO pages_fts(rowid, title, body) VALUES (?1, ?2, ?3)")?;
        for row in rows {
            let (id, title, plain) = row?;
            insert.execute(params![id, title, fts_normalize(&plain)])?;
        }
        Ok(())
    }

    /// Full-text search over article plain text. Phrase-oriented: the query is
    /// matched as an ordered token sequence (FTS5 phrase).
    pub fn search_fulltext(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        let q = fts_normalize(query).trim().to_string();
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let has_fts: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type IN ('table','view') AND name = 'pages_fts'",
            [],
            |r| r.get(0),
        )?;
        if has_fts == 0 {
            bail!("Full-text index missing; run `nw update --force` once.");
        }

        let match_q = build_fts_match_query(&q);
        let mut stmt = self.conn.prepare(
            "SELECT p.title,
                    snippet(pages_fts, 1, '«', '»', '…', 14)
             FROM pages_fts
             JOIN pages p ON p.id = pages_fts.rowid
             WHERE pages_fts MATCH ?1
             ORDER BY bm25(pages_fts)
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![match_q, limit as i64], |r| {
            Ok(SearchHit {
                title: r.get(0)?,
                snippet: r.get::<_, String>(1)?.replace('\n', " "),
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn upsert_template_usage(&self, counts: &[(String, i64)]) -> Result<()> {
        let mut stmt = self
            .conn
            .prepare("INSERT INTO template_usage(template, count) VALUES(?1, ?2)")?;
        for (name, count) in counts {
            stmt.execute(params![name, count])?;
        }
        Ok(())
    }

    /// Unresolved replacechars legend RHSes collected during render.
    pub fn upsert_ttymap_legend_misses(
        &self,
        rows: &[(String, String, String, String, i64)],
    ) -> Result<()> {
        // kind, rhs, example_page, example_key, count
        self.conn
            .execute("DELETE FROM ttymap_legend_misses", [])?;
        let mut stmt = self.conn.prepare(
            "INSERT INTO ttymap_legend_misses(kind, rhs, example_page, example_key, count)
             VALUES(?1, ?2, ?3, ?4, ?5)",
        )?;
        for (kind, rhs, page, key, count) in rows {
            stmt.execute(params![kind, rhs, page, key, count])?;
        }
        Ok(())
    }

    /// (kind, rhs, example_page, example_key, count)
    pub fn ttymap_legend_misses(&self) -> Result<Vec<TtymapLegendMissRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT kind, rhs, example_page, example_key, count
             FROM ttymap_legend_misses
             ORDER BY count DESC, kind, rhs",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
            ))
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn page_by_title(&self, title: &str) -> Result<Option<PageRow>> {
        let folded = normalize_title(title).to_lowercase();
        self.conn
            .query_row(
                "SELECT id, title, namespace, redirect_to, browsable, body_json, plain_text, raw_text
                 FROM pages WHERE folded = ?1
                 ORDER BY title != ?2, redirect_to IS NOT NULL, id
                 LIMIT 1",
                params![folded, title],
                |r| {
                    Ok(PageRow {
                        id: r.get(0)?,
                        title: r.get(1)?,
                        namespace: r.get(2)?,
                        redirect_to: r.get(3)?,
                        browsable: r.get::<_, i32>(4)? != 0,
                        body_json: r.get(5)?,
                        plain_text: r.get(6)?,
                        raw_text: r.get(7)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    /// Resolve redirects; returns (final page, optional "redirected from" title).
    pub fn resolve_page(&self, title: &str) -> Result<(PageRow, Option<String>)> {
        let mut current = title.to_string();
        let mut from = None;
        let mut seen = std::collections::HashSet::new();
        loop {
            let Some(page) = self.page_by_title(&current)? else {
                if let Some(from) = &from {
                    bail!("No article for '{from}' (redirects to missing '{current}')");
                }
                bail!("No article named '{title}'");
            };
            if seen.contains(&page.id) {
                bail!("Redirect loop at '{current}'");
            }
            seen.insert(page.id);
            match &page.redirect_to {
                Some(target) if !target.is_empty() => {
                    if from.is_none() {
                        from = Some(page.title.clone());
                    }
                    current = target.clone();
                }
                _ => return Ok((page, from)),
            }
        }
    }

    /// Titles shown in fuzzy jump: real articles, plus redirect aliases that
    /// actually resolve to a stored page (skips `Pm.h` → missing `Source:…`).
    pub fn browsable_titles(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT title, folded, redirect_to FROM pages WHERE browsable = 1",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?;

        // folded → (title, redirect_to) for in-memory redirect walking.
        // Prefer a real article over a capitalization redirect when both share
        // a fold (`Gauntlets of power` vs `Gauntlets of Power` → same fold).
        // Otherwise aliases like `GoP` look like a redirect loop and get dropped
        // while `GoP/zh-CN` (unique fold) still appears.
        let mut by_folded: std::collections::HashMap<String, (String, Option<String>)> =
            std::collections::HashMap::new();
        let mut articles: Vec<String> = Vec::new();
        let mut redirects: Vec<(String, String)> = Vec::new(); // (title, target)
        for row in rows {
            let (title, folded, redirect_to) = row?;
            let target = redirect_to
                .as_ref()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            match by_folded.entry(folded) {
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert((title.clone(), target.clone()));
                }
                std::collections::hash_map::Entry::Occupied(mut e) => {
                    if e.get().1.is_some() && target.is_none() {
                        e.insert((title.clone(), None));
                    }
                }
            }
            match target {
                None => articles.push(title),
                Some(t) => redirects.push((title, t)),
            }
        }

        let mut out = articles;
        for (title, _) in &redirects {
            if redirect_resolves(&by_folded, title) {
                out.push(title.clone());
            }
        }
        out.sort();
        Ok(out)
    }

    pub fn namespace_counts(&self) -> Result<Vec<(i32, i64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT namespace, COUNT(*) FROM pages GROUP BY namespace ORDER BY COUNT(*) DESC",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn top_templates(&self, limit: usize) -> Result<Vec<(String, i64)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT template, count FROM template_usage ORDER BY count DESC LIMIT ?1")?;
        let rows = stmt.query_map(params![limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn count_module_mentions(&self) -> Result<i64> {
        self.conn
            .query_row(
                "SELECT COUNT(*) FROM pages WHERE raw_text LIKE '%#invoke%' OR raw_text LIKE '%Module:%'",
                [],
                |r| r.get(0),
            )
            .map_err(Into::into)
    }

    pub fn sample_module_pages(&self, limit: usize) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT title FROM pages
             WHERE raw_text LIKE '%#invoke%' OR title LIKE 'Module:%'
             ORDER BY title LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| r.get(0))?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn article_count(&self) -> Result<i64> {
        self.conn
            .query_row(
                "SELECT COUNT(*) FROM pages WHERE namespace = 0 AND browsable = 1 AND (redirect_to IS NULL OR redirect_to = '')",
                [],
                |r| r.get(0),
            )
            .map_err(Into::into)
    }
}

/// Whether a redirect alias walks to a real stored page (not a missing Source:/etc.).
fn redirect_resolves(
    by_folded: &std::collections::HashMap<String, (String, Option<String>)>,
    start_title: &str,
) -> bool {
    let mut current = normalize_title(start_title).to_lowercase();
    let mut seen = std::collections::HashSet::new();
    for _ in 0..16 {
        if !seen.insert(current.clone()) {
            return false;
        }
        let Some((_title, redirect_to)) = by_folded.get(&current) else {
            return false;
        };
        match redirect_to {
            Some(target) if !target.is_empty() => {
                current = normalize_title(target).to_lowercase();
            }
            _ => return true,
        }
    }
    false
}

pub fn wiki_url(title: &str) -> String {
    let encoded = title.replace(' ', "_");
    // MediaWiki title encoding: percent-encode special chars lightly
    let encoded = urlencoding_basic(&encoded);
    format!("https://nethackwiki.com/wiki/{encoded}")
}

/// Normalize curly quotes/dashes so typed ASCII queries match rendered text.
pub fn fts_normalize(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' | '\u{2032}' => '\'',
            '\u{201C}' | '\u{201D}' | '\u{2033}' => '"',
            '\u{2013}' | '\u{2014}' => '-',
            c => c,
        })
        .collect()
}

/// Build an FTS5 MATCH expression: phrase search over the normalized query.
fn build_fts_match_query(query: &str) -> String {
    let trimmed = query.trim().trim_matches(|c| c == '"' || c == '\'');
    // FTS5 phrase: double any embedded quotes.
    let escaped = trimmed.replace('"', "\"\"");
    format!("\"{escaped}\"")
}

fn urlencoding_basic(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' | '.' | '~' | ':' | '/' => out.push(c),
            _ => {
                for b in c.to_string().as_bytes() {
                    out.push_str(&format!("%{b:02X}"));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn fuzzy_titles_omit_redirects_to_missing_pages() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("wiki.sqlite3");
        let db = Db::open_readwrite(&path).unwrap();
        Db::create_schema(db.connection()).unwrap();
        db.conn
            .pragma_update(None, "application_id", APP_ID)
            .unwrap();

        db.insert_page(
            "Bag of holding",
            0,
            None,
            true,
            "1",
            "2024-01-01T00:00:00Z",
            None,
            Some(&Document::default()),
        )
        .unwrap();
        db.insert_page(
            "BoH",
            0,
            Some("Bag of holding"),
            true,
            "2",
            "2024-01-01T00:00:00Z",
            None,
            None,
        )
        .unwrap();
        // Like Pm.h → Source:… which we do not ingest.
        db.insert_page(
            "Pm.h",
            0,
            Some("Source:NetHack 3.4.3/include/pm.h"),
            true,
            "3",
            "2024-01-01T00:00:00Z",
            None,
            None,
        )
        .unwrap();

        let titles = db.browsable_titles().unwrap();
        assert!(titles.iter().any(|t| t == "Bag of holding"), "{titles:?}");
        assert!(titles.iter().any(|t| t == "BoH"), "alias kept: {titles:?}");
        assert!(
            !titles.iter().any(|t| t == "Pm.h"),
            "broken Source: redirect must not be fuzzy-listed: {titles:?}"
        );

        let err = db.resolve_page("Pm.h").unwrap_err().to_string();
        assert!(err.contains("missing"), "{err}");
        assert!(err.contains("Source:"), "{err}");
    }

    #[test]
    fn fuzzy_titles_keep_aliases_despite_capitalization_redirects() {
        // GoP → Gauntlets of power, plus a capitalization redirect that shares
        // the same folded key as the real article.
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("wiki.sqlite3");
        let db = Db::open_readwrite(&path).unwrap();
        Db::create_schema(db.connection()).unwrap();
        db.conn
            .pragma_update(None, "application_id", APP_ID)
            .unwrap();

        db.insert_page(
            "Gauntlets of Power",
            0,
            Some("Gauntlets of power"),
            true,
            "1",
            "2024-01-01T00:00:00Z",
            None,
            None,
        )
        .unwrap();
        db.insert_page(
            "Gauntlets of power",
            0,
            None,
            true,
            "2",
            "2024-01-01T00:00:00Z",
            None,
            Some(&Document::default()),
        )
        .unwrap();
        db.insert_page(
            "GoP",
            0,
            Some("Gauntlets of power"),
            true,
            "3",
            "2024-01-01T00:00:00Z",
            None,
            None,
        )
        .unwrap();
        db.insert_page(
            "GoP/zh-CN",
            0,
            Some("Gauntlets of power/zh-CN"),
            true,
            "4",
            "2024-01-01T00:00:00Z",
            None,
            None,
        )
        .unwrap();
        db.insert_page(
            "Gauntlets of power/zh-CN",
            0,
            None,
            true,
            "5",
            "2024-01-01T00:00:00Z",
            None,
            Some(&Document::default()),
        )
        .unwrap();

        let titles = db.browsable_titles().unwrap();
        assert!(
            titles.iter().any(|t| t == "GoP"),
            "GoP alias must remain fuzzy-findable: {titles:?}"
        );
        assert!(titles.iter().any(|t| t == "GoP/zh-CN"), "{titles:?}");
        assert!(db.resolve_page("GoP").is_ok(), "GoP must resolve");
    }
}
