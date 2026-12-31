//! Pragmatic MediaWiki wikitext → terminal document converter.
//!
//! High-quality presentation is iterative: tables, pre/maps, links, and common
//! markup are handled well; complex templates get audited fallbacks.

use crate::document::{Block, Document, LinkTarget, MapGlyph, Span, TableCell, TableRow};
use regex::Regex;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

static REDIRECT_RE: OnceLock<Regex> = OnceLock::new();
static COMMENT_RE: OnceLock<Regex> = OnceLock::new();
static REF_RE: OnceLock<Regex> = OnceLock::new();
static SECTION_TAG_RE: OnceLock<Regex> = OnceLock::new();
static SIMPLETABS_TAG_RE: OnceLock<Regex> = OnceLock::new();
static PRE_RE: OnceLock<Regex> = OnceLock::new();
static BR_RE: OnceLock<Regex> = OnceLock::new();
static ANY_TAG_RE: OnceLock<Regex> = OnceLock::new();
static MATH_RE: OnceLock<Regex> = OnceLock::new();
static FRAC_TEX_RE: OnceLock<Regex> = OnceLock::new();
static INF_UL_RE: OnceLock<Regex> = OnceLock::new();
static INF_LI_OPEN_RE: OnceLock<Regex> = OnceLock::new();
static INF_LI_CLOSE_RE: OnceLock<Regex> = OnceLock::new();
static INF_SMALL_RE: OnceLock<Regex> = OnceLock::new();
static INF_NOWIKI_RE: OnceLock<Regex> = OnceLock::new();
static INVOKE_RE: OnceLock<Regex> = OnceLock::new();
static TTYMAP_RE: OnceLock<Regex> = OnceLock::new();
static TTYMAP_RULES_RE: OnceLock<Regex> = OnceLock::new();
static TTYMAP_SPAN_RE: OnceLock<Regex> = OnceLock::new();
static FLOAT_MAP_TABLE_RE: OnceLock<Regex> = OnceLock::new();
static NOWIKI_BLOCK_RE: OnceLock<Regex> = OnceLock::new();
static REFERENCES_TAG_RE: OnceLock<Regex> = OnceLock::new();
static REFERENCES_HEADING_RE: OnceLock<Regex> = OnceLock::new();

/// Private-use placeholders so `<nowiki>` pipes/braces survive template splitting.
const NOWIKI_PIPE: char = '\u{E000}';
const NOWIKI_LBRACE: char = '\u{E001}'; // `{{`
const NOWIKI_RBRACE: char = '\u{E002}'; // `}}`
const NOWIKI_LCURLY: char = '\u{E003}'; // `{`
const NOWIKI_RCURLY: char = '\u{E004}'; // `}` — so `{{blue|<nowiki>}</nowiki>}}` stays unambiguous

fn re(slot: &'static OnceLock<Regex>, pattern: &'static str) -> &'static Regex {
    slot.get_or_init(|| Regex::new(pattern).expect("valid regex"))
}

pub fn parse_redirect(raw: &str) -> Option<String> {
    let re = re(
        &REDIRECT_RE,
        r"(?is)^\s*#redirect\s*:?\s*\[\[\s*:?([^\]|#]+)(?:#[^\]|]*)?(?:\|[^\]]*)?\]\]",
    );
    re.captures(raw)
        .map(|c| normalize_title(c.get(1).unwrap().as_str()))
}

/// A replacechars legend entry whose RHS we could not turn into glyphs.
#[derive(Debug, Clone)]
pub struct TtymapLegendMiss {
    pub page: String,
    pub key: String,
    pub rhs: String,
    /// Coarse classifier for grouping audits (`mcsl`, `link`, `other`, …).
    pub kind: String,
}

impl TtymapLegendMiss {
    pub fn classify_rhs(rhs: &str) -> String {
        let s = rhs.trim();
        if s.starts_with("{{") {
            if let Some((_, inner)) = find_balanced_str(s, 2) {
                let name = inner.split('|').next().unwrap_or(inner).trim();
                return normalize_title(name).to_ascii_lowercase();
            }
            return "template?".into();
        }
        if s.starts_with("[[") {
            return "wikilink".into();
        }
        if s.starts_with('&') {
            return "entity".into();
        }
        "literal".into()
    }
}

/// Fast update-time render: structure markup + shallow template flattening.
///
/// Full MediaWiki expansion is too slow for bulk ingest. We apply curated
/// presentation rules and light lookups (e.g. `Monsym/*`, colors) instead.
#[cfg(test)]
pub fn render_fast(
    raw: &str,
    templates: &HashMap<String, String>,
    page_title: Option<&str>,
) -> Document {
    render_fast_diag(raw, templates, page_title, None)
}

/// Like [`render_fast`], but records unresolved ttymap legend RHSes.
pub fn render_fast_diag(
    raw: &str,
    templates: &HashMap<String, String>,
    page_title: Option<&str>,
    mut legend_misses: Option<&mut Vec<TtymapLegendMiss>>,
) -> Document {
    reset_expand_state();
    let cleaned = preprocess(raw);
    if let Some(target) = parse_redirect(&cleaned) {
        return Document {
            blocks: vec![Block::Notice {
                text: format!("Redirect to {target}"),
            }],
        };
    }

    // Protect <nowiki> interiors before template flatten (pipes would split args).
    let protected = protect_nowiki(&cleaned);
    // Peel `{{lightgray|<replacecharsblock>…}}` before expand — otherwise
    // find_balanced for the color template can close early on legend `}}`
    // and never leave a clean block for TTYMAP_RE to match (Drowning).
    let protected = unwrap_color_wrapped_replacechars(&protected);
    // Expand ttymaps *before* flatten so legend color templates ({{red|…}})
    // are still visible for colored map rendering. Pass templates so legend
    // entries like {{monsym|oracle}} resolve to glyphs.
    let with_maps = expand_ttymaps(
        &protected,
        templates,
        page_title,
        legend_misses.as_deref_mut(),
    );
    // Floatright map+caption tables would smash <pre> newlines into one cell;
    // hoist them to standalone map + caption blocks.
    let with_maps = unwrap_float_map_tables(&with_maps);
    // Also peel color/div wrappers left around an already-expanded `<pre>`.
    let with_maps = unwrap_ttymap_chrome(&with_maps);
    let flattened = flatten_templates_shallow(&with_maps, templates, 0, page_title);
    // Expanded templates (e.g. {{alignment}}) can introduce File:/Image: links
    // after the pre-flatten strip in preprocess.
    let flattened = strip_media_and_category_links(&flattened);
    // Maps that live *inside* templates ({{drawbridgeradius}}, {{lightradius}},
    // …) only appear after flatten — expand those too. Legend colors are already
    // `<span c="…">` from the color handlers.
    let flattened = expand_ttymaps(&flattened, templates, page_title, legend_misses);
    let flattened = unwrap_float_map_tables(&flattened);
    let flattened = unwrap_ttymap_chrome(&flattened);
    let flattened = unwrap_caption_around_ttymap(&flattened);
    let restored = restore_nowiki_placeholders(&flattened);
    Document {
        blocks: parse_blocks(&restored),
    }
}

// High enough for {{wand of}} → {{of}} → nested {{#if}} chains.
const MAX_SHALLOW_DEPTH: u8 = 10;
/// Cap map-expansions per page render (cycle/fan-out guard).
const MAX_EXPAND_NODES: u32 = 8_000;

thread_local! {
    static EXPAND_STATE: RefCell<ExpandState> = RefCell::new(ExpandState::default());
}

#[derive(Default)]
struct ExpandState {
    nodes: u32,
    /// Templates currently mid-expansion (cycle detection).
    stack: HashSet<String>,
}

fn reset_expand_state() {
    EXPAND_STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.nodes = 0;
        s.stack.clear();
    });
}

/// Replace `{{templates}}` without full MediaWiki expansion.
fn flatten_templates_shallow(
    text: &str,
    templates: &HashMap<String, String>,
    depth: u8,
    page_title: Option<&str>,
) -> String {
    if depth > MAX_SHALLOW_DEPTH {
        return text.to_string();
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        // {{{param|default}}} → default or empty
        if i + 2 < bytes.len() && bytes[i] == b'{' && bytes[i + 1] == b'{' && bytes[i + 2] == b'{' {
            if let Some(end) = find_triple_close(bytes, i + 3) {
                let inner = &text[i + 3..end];
                if let Some((_, default)) = inner.split_once('|') {
                    out.push_str(default);
                }
                i = end + 3;
                continue;
            }
        }
        if i + 1 < bytes.len() && bytes[i] == b'{' && bytes[i + 1] == b'{' {
            if let Some((end, inner)) = find_balanced_str(text, i + 2) {
                out.push_str(&shallow_template_text(inner, templates, depth, page_title));
                i = end;
                continue;
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Match the `}}}` that closes a `{{{…}}}` param, respecting nested `{{{…}}}`.
fn find_triple_close(bytes: &[u8], start: usize) -> Option<usize> {
    let mut depth = 1i32;
    let mut i = start;
    while i + 2 < bytes.len() {
        if bytes[i] == b'{' && bytes[i + 1] == b'{' && bytes[i + 2] == b'{' {
            depth += 1;
            i += 3;
            continue;
        }
        if bytes[i] == b'}' && bytes[i + 1] == b'}' && bytes[i + 2] == b'}' {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
            i += 3;
            continue;
        }
        i += 1;
    }
    None
}

fn shallow_template_text(
    inner: &str,
    templates: &HashMap<String, String>,
    depth: u8,
    page_title: Option<&str>,
) -> String {
    // Trim start only — trailing spaces matter for `{{rn1|x|y| to }}`.
    let inner = inner.trim_start();
    if inner.is_empty() {
        return String::new();
    }
    // Magic words / parser functions (before split — names contain `:`).
    if let Some(rest) = inner.strip_prefix("lcfirst:") {
        let text = flatten_templates_shallow(rest, templates, depth + 1, page_title);
        return lcfirst(&text);
    }
    if let Some(rest) = inner.strip_prefix("lc:") {
        let text = flatten_templates_shallow(rest, templates, depth + 1, page_title);
        return text.trim().to_lowercase();
    }
    if inner.starts_with('#') {
        return eval_parser_function(inner, templates, depth, page_title);
    }
    let (name, params) = split_template(inner);
    let name_lc = normalize_title(&name).to_ascii_lowercase();

    // Glyph / color wrappers — emit a span so parse_inline keeps the color.
    if is_color_template(&name_lc) {
        let text = flatten_templates_shallow(
            params
                .get("1")
                .or_else(|| params.get("2"))
                .map(|s| s.as_str())
                .unwrap_or(""),
            templates,
            depth + 1,
            page_title,
        );
        let text = decode_basic_entities(text.trim());
        let text = if text.is_empty() { " ".into() } else { text };
        let escaped = text
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        return format!("<span c=\"{name_lc}\">{escaped}</span>");
    }
    if name_lc == "color" || name_lc == "colour" {
        let color = params
            .get("1")
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "white".into());
        let text = flatten_templates_shallow(
            params.get("2").map(|s| s.as_str()).unwrap_or(""),
            templates,
            depth + 1,
            page_title,
        );
        let text = decode_basic_entities(text.trim());
        let text = if text.is_empty() { " ".into() } else { text };
        let escaped = text
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        return format!("<span c=\"{color}\">{escaped}</span>");
    }

    match name_lc.as_str() {
        "!" => return "|".into(),
        "=" => return "=".into(),
        "nbsp" | "space" => return " ".into(),
        "mdash" => return "—".into(),
        "ndash" => return "–".into(),
        "bullet" => return "•".into(),
        "frac" | "sfrac" => {
            // {{frac|y}} → 1/y; {{frac|x|y}} → x/y; {{frac|a|b|c}} → a b/c
            let a = params.get("1").map(|s| s.as_str()).unwrap_or("");
            let b = params.get("2").map(|s| s.as_str()).unwrap_or("");
            let c = params.get("3").map(|s| s.as_str()).unwrap_or("");
            return if !c.is_empty() {
                format!("{a} {b}/{c}")
            } else if !b.is_empty() {
                format!("{a}/{b}")
            } else if !a.is_empty() {
                format!("1/{a}")
            } else {
                "/".into()
            };
        }
        // Template:davg — average of n1dy1+n2dy2+n3dy3+bonus (Weapon damage cols).
        "davg" => {
            let n = |k: &str| -> f64 {
                params
                    .get(k)
                    .and_then(|s| s.trim().parse().ok())
                    .unwrap_or(0.0)
            };
            // E[ndy] = n*(y+1)/2
            let die_avg = |count: f64, faces: f64| (count * faces + count) / 2.0;
            let mut total =
                die_avg(n("1"), n("2")) + die_avg(n("3"), n("4")) + die_avg(n("5"), n("6"));
            if let Some(bonus) = params.get("bonus") {
                total += eval_simple_expr(bonus).unwrap_or(0.0);
            }
            return format_mw_number(total);
        }
        // Template:rn1|x|y|sep → y–(y+x-1) (Poison damage ranges, etc.).
        "rn1" => {
            let x: i64 = params
                .get("1")
                .and_then(|s| s.trim().parse().ok())
                .unwrap_or(0);
            let y: i64 = params
                .get("2")
                .and_then(|s| s.trim().parse().ok())
                .unwrap_or(0);
            let sep = params.get("3").map(|s| s.as_str()).unwrap_or("–");
            return format!("{y}{sep}{}", y + x - 1);
        }
        "kbd" => {
            let key = params.get("1").map(|s| s.as_str()).unwrap_or("");
            return format!("[{key}]");
        }
        "message" => {
            // Match Template:message (;term / :def) so each message is its own
            // definition-list entry instead of one run-on paragraph.
            let msg = flatten_templates_shallow(
                params.get("1").map(|s| s.as_str()).unwrap_or(""),
                templates,
                depth + 1,
                page_title,
            );
            let expl = flatten_templates_shallow(
                params.get("2").map(|s| s.as_str()).unwrap_or(""),
                templates,
                depth + 1,
                page_title,
            );
            let msg = msg.trim();
            let expl = expl.trim();
            // No trailing blank line — consecutive {{message}} stay one DefList.
            return if expl.is_empty() {
                format!("; “{msg}”")
            } else {
                format!("; “{msg}”\n: {expl}")
            };
        }
        "monsym" => {
            let mon = params.get("1").map(|s| s.as_str()).unwrap_or("");
            return resolve_monsym(mon, templates, depth, page_title);
        }
        // Template:Msl → [[mon|{{monsym}}]] (colored glyph is the link label).
        "msl" => {
            let mon = params.get("1").map(|s| s.as_str()).unwrap_or("");
            let sym = resolve_monsym(mon, templates, depth, page_title);
            return format!("[[{mon}|{sym}]]");
        }
        "monsymlink" => {
            let mon = params.get("1").map(|s| s.as_str()).unwrap_or("");
            let sym = resolve_monsym(mon, templates, depth, page_title);
            let mode = params.get("2").map(|s| s.as_str()).unwrap_or("");
            return match mode {
                "after" => format!("[[{mon}|{mon}]] {sym}"),
                "only" => format!("[[{mon}|{sym}]]"),
                // Default: glyph + name, both inside the link label.
                _ => format!("[[{mon}|{sym} {mon}]]"),
            };
        }
        // Monster-class letter templates — page titles come from
        // Template:Monclasslink / Template:Monclassname, not `{letter} (monster class)`.
        "mcsl" => {
            // Emit a color span directly — returned text is not re-flattened.
            let class = params.get("1").map(|s| s.as_str()).unwrap_or("");
            let target = monclass_link_target(class);
            let glyph = monclass_glyph(class);
            return format!("[[{target}|<span c=\"white\">{glyph}</span>]]");
        }
        "monclasslink" => {
            let class = params.get("1").map(|s| s.as_str()).unwrap_or("");
            let target = monclass_link_target(class);
            let label = params
                .get("2")
                .cloned()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| monclass_name(class).to_string());
            return format!("[[{target}|{label}]]");
        }
        "monclassname" => {
            let class = params.get("1").map(|s| s.as_str()).unwrap_or("");
            return monclass_name(class).to_string();
        }
        "monclasssym" => {
            let class = params.get("1").map(|s| s.as_str()).unwrap_or("");
            let glyph = monclass_glyph(class);
            let color = monclasssym_color(class);
            return format!("<span c=\"{color}\">{glyph}</span>");
        }
        "monclass" => {
            let class = params.get("1").map(|s| s.as_str()).unwrap_or("");
            let glyph = monclass_glyph(class);
            let color = monclasssym_color(class);
            let target = monclass_link_target(class);
            let name = monclass_name(class);
            return format!("<span c=\"{color}\">{glyph}</span> [[{target}|{name}]]");
        }
        "encyclopedia" => {
            return format_encyclopedia(&params, templates, depth, page_title);
        }
        "right-align" | "floatright" => {
            let text = flatten_templates_shallow(
                params.get("1").map(|s| s.as_str()).unwrap_or(""),
                templates,
                depth + 1,
                page_title,
            );
            return format!("\n{}\n", text.trim());
        }
        "monster" | "weapon" | "armor" | "tool" | "artifact"
        | "artifact weapon" | "artifact armor" | "artifact tool"
        | "potion" | "amulet" | "scroll" | "ring" | "wand" | "gem"
        | "spellbook" | "comestible" | "item" => {
            return format_entity_box(&name_lc, &params, templates, depth, page_title);
        }
        "random appearance" | "randomised appearance" => {
            return "[[Randomised appearance|random]]".into();
        }
        "level" => {
            return format_level_box(&params, templates, depth, page_title);
        }
        "attributes" => return format_attributes(&params),
        // Template:bugstatus — status label with foreground color (wiki uses
        // cell backgrounds; we map those hues to text color only).
        "bugstatus" => {
            let label = params
                .get("1")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or("Unknown");
            let color = bugstatus_fg_color(label);
            let escaped = label
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            return format!("<span c=\"{color}\">{escaped}</span>");
        }
        // Table cell markers from Template:yes / Template:no / Template:partial.
        "yes" => {
            return params
                .get("1")
                .cloned()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "Yes".into());
        }
        "no" => {
            return params
                .get("1")
                .cloned()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "No".into());
        }
        "partial" => {
            let text = params
                .get("1")
                .cloned()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "Partial".into());
            return format!("''{text}''");
        }
        "guidebook" => {
            // Don't expand Template:guidebook from the map — it uses #tag:poem and
            // its <noinclude> docs recurse. Emit the snippet as a callout instead.
            let body = flatten_templates_shallow(
                params.get("1").map(|s| s.as_str()).unwrap_or(""),
                templates,
                depth + 1,
                page_title,
            );
            return format_guidebook_note(body.trim());
        }
        "upcoming" | "recent" => {
            return format_version_note(&name_lc, &params, templates, depth, page_title);
        }
        "commit" => {
            let hash = params.get("1").map(|s| s.as_str()).unwrap_or("");
            let short = if hash.len() >= 8 { &hash[..8] } else { hash };
            let label = params
                .get("2")
                .cloned()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("commit {short}"));
            if hash.is_empty() {
                return label;
            }
            return format!(
                "[https://github.com/NetHack/NetHack/commit/{hash} {label}]"
            );
        }
        // Chrome / maintenance — suppress.
        "clear" | "stub" | "wikipedia" | "refimprove" | "cleanup" | "refsrc"
        | "todo" | "needhelp" | "tocright" | "otheruses" | "disambig" | "translation"
        | "languages" | "cnlink" | "main" | "for" => return String::new(),
        "nowrap" | "nobr" | "abbr" | "tooltip" => {
            return params
                .get("1")
                .or_else(|| params.get("2"))
                .cloned()
                .unwrap_or_default();
        }
        // Version / variant badges are wiki chrome — suppress (not useful in TUI).
        name
            if name.starts_with("nethack-")
                || name.starts_with("variant-")
                || name.starts_with("slashem-")
                || name.starts_with("dnethack-")
                || name == "obsolete"
                || name == "noversion"
                || name == "variant-noversion"
                || name == "version icon"
                || name == "top icon" =>
        {
            return String::new();
        }
        _ => {}
    }

    // Controlled expand: map lookup when the cleaned body looks safe. Side/nav
    // boxes are suppressed (empty). Unsafe bodies fall through to arg1.
    match try_controlled_expand(&name_lc, &params, templates, depth, page_title) {
        ControlledExpand::Done(s) => return s,
        ControlledExpand::Fallback => {}
    }

    // Subpage glyph templates: Monsym/dingo → expand from template map.
    if name_lc.starts_with("monsym/") {
        if let Some(body) = template_lookup(templates, &name_lc) {
            let body = clean_template_body(&body);
            return flatten_templates_shallow(&body, templates, depth + 1, page_title);
        }
    }

    params
        .get("1")
        .or_else(|| params.get("text"))
        .cloned()
        .unwrap_or_default()
}

enum ControlledExpand {
    /// Expanded text, or intentionally empty (side/nav/chrome suppress).
    Done(String),
    /// Not handled — caller should use arg1 / text fallback.
    Fallback,
}

/// Hybrid map expand: clean → safety/side checks → substitute → shallow-flatten.
fn try_controlled_expand(
    name_lc: &str,
    params: &HashMap<String, String>,
    templates: &HashMap<String, String>,
    depth: u8,
    page_title: Option<&str>,
) -> ControlledExpand {
    if depth > MAX_SHALLOW_DEPTH {
        return ControlledExpand::Fallback;
    }
    let over_budget = EXPAND_STATE.with(|s| s.borrow().nodes >= MAX_EXPAND_NODES);
    if over_budget {
        return ControlledExpand::Fallback;
    }
    let Some((key, cleaned)) = lookup_template_cleaned(name_lc, templates) else {
        return ControlledExpand::Fallback;
    };
    if is_side_or_chrome(name_lc, &cleaned) || is_side_or_chrome(&key, &cleaned) {
        return ControlledExpand::Done(String::new());
    }
    if !is_safe_to_expand(&cleaned) {
        return ControlledExpand::Fallback;
    }
    // Break A→…→A cycles (and treat redirect target key as the identity).
    let cycle = EXPAND_STATE.with(|s| {
        let s = s.borrow();
        s.stack.contains(name_lc) || s.stack.contains(&key)
    });
    if cycle {
        return ControlledExpand::Done(String::new());
    }

    EXPAND_STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.nodes += 1;
        s.stack.insert(key.clone());
    });
    let substituted = substitute_template_params(&cleaned, params);
    let out = flatten_templates_shallow(&substituted, templates, depth + 1, page_title);
    EXPAND_STATE.with(|s| {
        s.borrow_mut().stack.remove(&key);
    });
    // Drop template-indent leftovers so inline expands don't break paragraphs.
    ControlledExpand::Done(out.trim_end().to_string())
}

/// Look up `name_lc`, follow `#REDIRECT`s, return `(final_key, cleaned_body)`.
fn lookup_template_cleaned(
    name_lc: &str,
    templates: &HashMap<String, String>,
) -> Option<(String, String)> {
    let mut key = name_lc.to_string();
    let mut body = template_lookup(templates, &key)?;
    for _ in 0..4 {
        let cleaned = clean_template_body(&body);
        if let Some(target) = parse_redirect(&cleaned) {
            let target = target
                .strip_prefix("Template:")
                .or_else(|| target.strip_prefix("template:"))
                .unwrap_or(&target);
            key = normalize_title(target).to_ascii_lowercase();
            body = template_lookup(templates, &key)?;
            continue;
        }
        return Some((key, cleaned));
    }
    None
}

/// Floating side panels / nav chrome — suppress rather than dump into the TUI.
fn is_side_or_chrome(name_lc: &str, cleaned: &str) -> bool {
    match name_lc {
        "community" | "featured" | "languages" | "wikipedia" | "tocright"
        | "nethack versions" | "keyboard commands" | "ascii" | "items" | "monsters"
        | "gods" | "features" | "religion" => return true,
        _ => {}
    }
    let lower = cleaned.to_ascii_lowercase();
    lower.contains("thumb tright")
        || lower.contains("hoverlist")
        || lower.contains("class=\"navbox\"")
        || lower.contains("class='navbox'")
}

/// Bodies we refuse to map-expand (fall through to arg1). Mini `#if`/`#switch` OK.
fn is_safe_to_expand(cleaned: &str) -> bool {
    if cleaned.len() > 80_000 {
        return false;
    }
    let lower = cleaned.to_ascii_lowercase();
    !lower.contains("#invoke:") && !lower.contains("#tag:")
}

fn lcfirst(s: &str) -> String {
    let s = s.trim();
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => {
            let mut out = c.to_lowercase().collect::<String>();
            out.push_str(chars.as_str());
            out
        }
        None => String::new(),
    }
}

/// Minimal MediaWiki parser-function stubs used by link-shaping templates.
fn eval_parser_function(
    inner: &str,
    templates: &HashMap<String, String>,
    depth: u8,
    page_title: Option<&str>,
) -> String {
    // Nested #if/#switch in Template:of leave indent whitespace after the
    // chosen branch; trim_end so it doesn't become MediaWiki "pre" lines.
    let flatten = |s: &str| {
        flatten_templates_shallow(s, templates, depth + 1, page_title)
            .trim_end()
            .to_string()
    };

    if let Some(expr) = inner.strip_prefix("#expr:") {
        return format_mw_number(eval_simple_expr(expr).unwrap_or(0.0));
    }
    if let Some(rest) = inner.strip_prefix("#if:") {
        let parts = split_pipe_top(rest);
        let cond = flatten(parts.first().map(|s| s.as_str()).unwrap_or(""));
        let then = parts.get(1).map(|s| s.as_str()).unwrap_or("");
        let else_ = parts.get(2).map(|s| s.as_str()).unwrap_or("");
        return if cond.trim().is_empty() {
            flatten(else_)
        } else {
            flatten(then)
        };
    }
    if let Some(rest) = inner.strip_prefix("#ifeq:") {
        let parts = split_pipe_top(rest);
        let a = flatten(parts.first().map(|s| s.as_str()).unwrap_or(""));
        let b = flatten(parts.get(1).map(|s| s.as_str()).unwrap_or(""));
        let yes = parts.get(2).map(|s| s.as_str()).unwrap_or("");
        let no = parts.get(3).map(|s| s.as_str()).unwrap_or("");
        return if a.trim() == b.trim() {
            flatten(yes)
        } else {
            flatten(no)
        };
    }
    if let Some(rest) = inner.strip_prefix("#switch:") {
        return eval_switch(rest, templates, depth, page_title);
    }
    // #invoke / #tag / unknown — drop.
    String::new()
}

/// `{{#switch: value | case | case2=result | #default=… | bare-default }}`
fn eval_switch(
    rest: &str,
    templates: &HashMap<String, String>,
    depth: u8,
    page_title: Option<&str>,
) -> String {
    let flatten = |s: &str| {
        flatten_templates_shallow(s, templates, depth + 1, page_title)
            .trim_end()
            .to_string()
    };
    let parts = split_pipe_top(rest);
    if parts.is_empty() {
        return String::new();
    }
    let value = flatten(&parts[0]);
    let value = value.trim();

    let mut pending: Vec<String> = Vec::new();
    let mut default = String::new();

    for part in parts.iter().skip(1) {
        if let Some((k, v)) = split_named_param(part) {
            let key = k.trim();
            if key.eq_ignore_ascii_case("#default") {
                default = v;
                pending.clear();
                continue;
            }
            let matched = key == value || pending.iter().any(|p| p.trim() == value);
            pending.clear();
            if matched {
                return flatten(&v);
            }
        } else {
            pending.push(part.clone());
        }
    }
    // MW: last unmatched pipe branch without `=` is the default.
    if let Some(last) = pending.last() {
        return flatten(last);
    }
    flatten(&default)
}

/// Replace `{{{name}}}` / `{{{name|default}}}` using the caller's params.
fn substitute_template_params(body: &str, params: &HashMap<String, String>) -> String {
    let bytes = body.as_bytes();
    let mut out = String::with_capacity(body.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if i + 2 < bytes.len() && bytes[i] == b'{' && bytes[i + 1] == b'{' && bytes[i + 2] == b'{'
        {
            if let Some(end) = find_triple_close(bytes, i + 3) {
                let inner = &body[i + 3..end];
                let (name, default) = match inner.split_once('|') {
                    Some((n, d)) => (n.trim(), Some(d)),
                    None => (inner.trim(), None),
                };
                if let Some(v) = params.get(name) {
                    out.push_str(v);
                } else if let Some(d) = default {
                    // Nested defaults: {{{2|{{{1}}}}} must resolve {{{1}}} too.
                    out.push_str(&substitute_template_params(d, params));
                }
                i = end + 3;
                continue;
            }
        }
        let ch = body[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_color_template(name: &str) -> bool {
    matches!(
        name,
        "white"
            | "black"
            | "red"
            | "green"
            | "blue"
            | "brown"
            | "cyan"
            | "magenta"
            | "yellow"
            | "orange"
            | "gray"
            | "grey"
            | "lightgray"
            | "lightgrey"
            | "darkgray"
            | "darkgrey"
            | "brightblue"
            | "brightgreen"
            | "brightmagenta"
            | "brightred"
            | "brightcyan"
            | "purple"
    )
}

/// Map wiki `.bugstatus.*` backgrounds to foreground color template names.
///
/// Note: `fixed` (lowercase) ≠ `Fixed` — the latter is wiki class `nextversion`.
fn bugstatus_fg_color(label: &str) -> &'static str {
    let trimmed = label.trim();
    if trimmed == "Fixed" {
        return "cyan"; // wiki: darkcyan / nextversion
    }
    match trimmed.to_ascii_lowercase().replace(' ', "_").as_str() {
        "open" => "red",
        "fixed" => "brightgreen", // wiki: lightgreen
        "help" => "yellow",
        "not_a_bug" => "brightblue", // wiki: lightblue
        "superseded" | "unknown" => "lightgray",
        _ => "lightgray",
    }
}

fn template_lookup(templates: &HashMap<String, String>, name_lc: &str) -> Option<String> {
    templates.get(name_lc).cloned()
}

/// Display glyph for a monster-class letter (`Template:Mcsl` / `Monclasssym`).
fn monclass_glyph(class: &str) -> String {
    let class = class.trim();
    if class.is_empty() || class == "&nbsp;" {
        return " ".into();
    }
    class.chars().next().unwrap_or('?').to_string()
}

/// Color for `Template:Monclasssym` (most classes white; singles match the monster).
fn monclasssym_color(class: &str) -> &'static str {
    match class.trim() {
        "l" => "green",
        "z" | "U" | "X" => "brown",
        "J" => "orange",
        _ => "white",
    }
}

/// `Template:Monclassname` — prose name for a class letter (drawing.c order).
fn monclass_name(class: &str) -> &'static str {
    match class.trim() {
        "a" => "ant or other insect",
        "b" => "blob",
        "c" => "cockatrice",
        "d" => "dog or other canine",
        "e" => "eye or sphere",
        "f" => "cat or other feline",
        "g" => "gremlin",
        "h" => "humanoid",
        "i" => "imp or minor demon",
        "j" => "jelly",
        "k" => "kobold",
        "l" => "leprechaun",
        "m" => "mimic",
        "n" => "nymph",
        "o" => "orc",
        "p" => "piercer",
        "q" => "quadruped",
        "r" => "rodent",
        "s" => "arachnid or centipede",
        "t" => "trapper or lurker above",
        "u" => "unicorn or horse",
        "v" => "vortex",
        "w" => "worm",
        "x" => "xan or other mythical/fantastic insect",
        "y" => "light",
        "z" => "zruty",
        "A" => "angelic being",
        "B" => "bat or bird",
        "C" => "centaur",
        "D" => "dragon",
        "E" => "elemental",
        "F" => "fungus or mold",
        "G" => "gnome",
        "H" => "giant humanoid",
        "I" => "invisible monster",
        "J" => "jabberwock",
        "K" => "Keystone Kop",
        "L" => "lich",
        "M" => "mummy",
        "N" => "naga",
        "O" => "ogre",
        "P" => "pudding or ooze",
        "Q" => "quantum mechanic",
        "R" => "rust monster or disenchanter",
        "S" => "snake",
        "T" => "troll",
        "U" => "umber hulk",
        "V" => "vampire",
        "W" => "wraith",
        "X" => "xorn",
        "Y" => "apelike creature",
        "Z" => "zombie",
        "@" => "human or elf",
        "" | "&nbsp;" => "ghost",
        "'" => "golem",
        "&" => "demon (monster class)",
        ";" => "sea monster",
        ":" => "lizard",
        "~" => "long worm tail",
        "]" => "mimic",
        _ => "monster class",
    }
}

/// `Template:Monclasslink` destination titles (disambiguated where the wiki needs it).
fn monclass_link_target(class: &str) -> &'static str {
    match class.trim() {
        "a" => "ant or other insect",
        "b" => "blob",
        "c" => "cockatrice (monster class)",
        "d" => "canine",
        "e" => "eye or sphere",
        "f" => "feline",
        "g" => "gremlin (monster class)",
        "h" => "humanoid (monster class)",
        "i" => "minor demon",
        "j" => "jelly",
        "k" => "kobold (monster class)",
        "l" => "leprechaun (monster class)",
        "m" => "mimic",
        "n" => "nymph (monster class)",
        "o" => "orc (monster class)",
        "p" => "piercer (monster class)",
        "q" => "quadruped",
        "r" => "rodent",
        "s" => "arachnid or centipede",
        "t" => "trapper or lurker above",
        "u" => "unicorn or horse",
        "v" => "vortex",
        "w" => "worm",
        "x" => "mythical insect",
        "y" => "light (monster class)",
        "z" => "zruty (monster class)",
        "A" => "angelic being",
        "B" => "bat or bird",
        "C" => "centaur (monster class)",
        "D" => "dragon",
        "E" => "elemental",
        "F" => "fungus or mold",
        "G" => "gnome (monster class)",
        "H" => "giant humanoid",
        "I" => "invisible monster",
        "J" => "jabberwock (monster class)",
        "K" => "Keystone Kop (monster class)",
        "L" => "lich (monster class)",
        "M" => "mummy",
        "N" => "naga",
        "O" => "ogre (monster class)",
        "P" => "pudding or ooze",
        "Q" => "quantum mechanic",
        "R" => "rust monster or disenchanter",
        "S" => "snake (monster class)",
        "T" => "troll (monster class)",
        "U" => "umber hulk (monster class)",
        "V" => "vampire (monster class)",
        "W" => "wraith (monster class)",
        "X" => "xorn (monster class)",
        "Y" => "apelike creature",
        "Z" => "zombie (monster class)",
        "@" => "human or elf",
        "" | "&nbsp;" => "ghost (monster class)",
        "'" => "golem",
        "&" => "demon (monster class)",
        ";" => "sea monster",
        ":" => "lizard (monster class)",
        "~" => "long worm tail",
        "]" => "mimic",
        // Unknown letter: keep old shape so something navigable remains.
        _ => "monster class",
    }
}

fn resolve_monsym(
    mon: &str,
    templates: &HashMap<String, String>,
    depth: u8,
    page_title: Option<&str>,
) -> String {
    let mon = mon.trim();
    if mon.is_empty() {
        return "?".into();
    }
    if depth > MAX_SHALLOW_DEPTH {
        return format!("[{mon}]");
    }
    if let Some(body) = lookup_monsym_body(mon, templates, depth) {
        let rendered = flatten_templates_shallow(&body, templates, depth + 1, page_title);
        let rendered = rendered.trim().to_string();
        if !rendered.is_empty() {
            return rendered;
        }
    }
    // Fallback: first letter placeholder.
    format!("[{mon}]")
}

/// Raw Monsym/* template body, following `#REDIRECT`s (oracle → Oracle).
fn lookup_monsym_body(
    mon: &str,
    templates: &HashMap<String, String>,
    depth: u8,
) -> Option<String> {
    if depth > MAX_SHALLOW_DEPTH {
        return None;
    }
    let key = format!("monsym/{}", normalize_title(mon).to_ascii_lowercase());
    let body = template_lookup(templates, &key)?;
    let body = clean_template_body(&body);
    if let Some(target) = parse_redirect(&body) {
        let target = target
            .strip_prefix("Template:")
            .or_else(|| target.strip_prefix("template:"))
            .unwrap_or(&target);
        let name = target
            .strip_prefix("Monsym/")
            .or_else(|| target.strip_prefix("monsym/"))
            .unwrap_or(target);
        return lookup_monsym_body(name, templates, depth + 1);
    }
    Some(body)
}

fn clean_template_body(body: &str) -> String {
    static NOINC: OnceLock<Regex> = OnceLock::new();
    static NOINC_BARE: OnceLock<Regex> = OnceLock::new();
    static ONLYINC: OnceLock<Regex> = OnceLock::new();
    static INCLUDE: OnceLock<Regex> = OnceLock::new();
    static INCLUDE_BODY: OnceLock<Regex> = OnceLock::new();
    static CAT: OnceLock<Regex> = OnceLock::new();
    static COMMENT: OnceLock<Regex> = OnceLock::new();
    let mut s = re(&COMMENT, r"(?s)<!--.*?-->")
        .replace_all(body, "")
        .into_owned();
    // When <includeonly>…</includeonly> is present, that is the only body that
    // should expand — otherwise <noinclude> docs (with nested {{template}} examples)
    // leak and recurse (Guidebook on role pages).
    let include_bits: Vec<String> = re(&INCLUDE_BODY, r"(?is)<includeonly>(.*?)</includeonly>")
        .captures_iter(&s)
        .map(|c| c[1].to_string())
        .collect();
    if !include_bits.is_empty() {
        s = include_bits.join("");
    } else {
        s = re(&NOINC, r"(?is)<noinclude>.*?</noinclude>")
            .replace_all(&s, "")
            .into_owned();
        // XML dump parsing often strips the angle brackets from HTML-like tags.
        s = re(&NOINC_BARE, r"(?is)noinclude.*?/noinclude")
            .replace_all(&s, "")
            .into_owned();
    }
    s = re(&ONLYINC, r"(?is)</?onlyinclude>")
        .replace_all(&s, "")
        .into_owned();
    s = re(&INCLUDE, r"(?is)</?includeonly>|includeonly|/includeonly")
        .replace_all(&s, "")
        .into_owned();
    s = re(&CAT, r"\[\[Category:[^\]]*\]\]")
        .replace_all(&s, "")
        .into_owned();
    s
}

/// NetHack in-game encyclopedia quote → callout box with optional attribution.
fn format_encyclopedia(
    params: &HashMap<String, String>,
    templates: &HashMap<String, String>,
    depth: u8,
    page_title: Option<&str>,
) -> String {
    let quote = flatten_templates_shallow(
        params
            .get("quote")
            .or_else(|| params.get("1"))
            .map(|s| s.as_str())
            .unwrap_or(""),
        templates,
        depth + 1,
        page_title,
    );
    let author = flatten_templates_shallow(
        params
            .get("author")
            .or_else(|| params.get("2"))
            .map(|s| s.as_str())
            .unwrap_or(""),
        templates,
        depth + 1,
        page_title,
    );
    let quote = quote.trim();
    let author = author.trim();
    let mut body = quote.to_string();
    if !author.is_empty() {
        if !body.is_empty() {
            body.push('\n');
        }
        body.push_str(author);
    }
    if body.is_empty() {
        return String::new();
    }
    // Same fence shape as upcoming/recent: <<<nw:label|… then body then >>>
    format!("\n<<<nw:encyclopedia|\n{body}\n>>>\n")
}

fn format_guidebook_note(body: &str) -> String {
    if body.is_empty() {
        return String::new();
    }
    // Guidebook snippets are often indented; keep relative indent, trim outer blank lines.
    let body = body.trim_matches('\n');
    format!("\n<<<nw:guidebook|\n{body}\n>>>\n")
}

/// [[Template:level]] dungeon-level infobox (Valley of the Dead, Delphi, …).
fn format_level_box(
    params: &HashMap<String, String>,
    templates: &HashMap<String, String>,
    depth: u8,
    page_title: Option<&str>,
) -> String {
    let name = params
        .get("1")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| page_title.map(|t| t.to_string()))
        .unwrap_or_else(|| "Level".into());

    let mut out = String::from("\n{|\n");
    out.push_str(&format!("!colspan=\"2\"| {name}\n"));

    let mut push_row = |label: &str, value: &str| {
        let value = value.trim();
        if value.is_empty() {
            return;
        }
        out.push_str("|-\n");
        out.push_str(&format!("| '''{label}''' || {value}\n"));
    };

    let branch = params.get("branch").map(|s| s.trim()).unwrap_or("");
    let from = params.get("from").map(|s| s.trim()).unwrap_or("");
    let to = params.get("to").map(|s| s.trim()).unwrap_or("");
    if !branch.is_empty() && !from.is_empty() {
        let the = matches!(
            branch,
            "End Game" | "Gnomish Mines" | "Dungeons of Doom"
        );
        let the = if the { "the " } else { "" };
        let range = if to.is_empty() || to == from {
            from.to_string()
        } else {
            format!("{from}–{to}")
        };
        push_row(
            "Location",
            &format!("Level {range} of {the}[[{branch}]]"),
        );
    }

    if let Some(prob) = params.get("probability").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        let v = flatten_templates_shallow(prob, templates, depth + 1, page_title);
        push_row("Probability", &clean_infobox_value(&v));
    }
    if let Some(variants) = params.get("variants").map(|s| s.trim()).filter(|s| !s.is_empty())
    {
        let v = flatten_templates_shallow(variants, templates, depth + 1, page_title);
        push_row("Variants", &clean_infobox_value(&v));
    }

    let flag = |key: &str| -> String {
        match params.get(key).map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("yes") => "Yes".into(),
            Some("no") => "No".into(),
            Some("") | None => "''varies''".into(),
            Some(other) => {
                // Partial / free-text note (preserve original casing from param).
                let raw = params.get(key).map(|s| s.trim()).unwrap_or(other);
                let v = flatten_templates_shallow(raw, templates, depth + 1, page_title);
                let v = clean_infobox_value(&v);
                if v.is_empty() {
                    "''varies''".into()
                } else if v.starts_with("''") {
                    v
                } else {
                    format!("''{v}''")
                }
            }
        }
    };

    push_row("[[Bones]]", &flag("bones"));
    push_row("[[Mappable]]", &flag("mapping"));
    push_row("[[teleportation|Teleportable]]", &flag("teleport"));
    push_row("[[digging|Diggable floor]]", &flag("digfloor"));
    push_row("[[digging|Diggable walls]]", &flag("digwalls"));

    out.push_str("|}\n");
    out
}

fn format_entity_box(
    kind: &str,
    params: &HashMap<String, String>,
    templates: &HashMap<String, String>,
    depth: u8,
    page_title: Option<&str>,
) -> String {
    // Item pages often pass a short |name=fire|; prefer the full page title
    // for the box header (matches how the wiki reads).
    let name = if matches!(
        kind,
        "potion"
            | "amulet"
            | "scroll"
            | "ring"
            | "wand"
            | "spellbook"
            | "comestible"
            | "gem"
            | "item"
    ) {
        page_title
            .map(|t| t.to_string())
            .or_else(|| params.get("name").cloned())
            .unwrap_or_else(|| kind.to_string())
    } else {
        params
            .get("name")
            .cloned()
            .or_else(|| page_title.map(|t| t.to_string()))
            .unwrap_or_else(|| kind.to_string())
    };

    // Emit a real wiki table so layout draws a bordered two-column infobox.
    let mut out = String::from("\n{|\n");
    // Wiki item boxes lead with a colored glyph (tile omitted in the TUI).
    let glyph = match kind {
        "potion" => Some(('!', "brightmagenta")),
        "amulet" => Some(('"', "cyan")),
        "scroll" => Some(('?', "white")),
        "ring" => Some(('=', "yellow")),
        "wand" => Some(('/', "cyan")),
        "spellbook" => Some(('+', "brightgreen")),
        "comestible" => Some(('%', "brown")),
        "gem" => Some(('*', "white")),
        "item" => {
            let sym = params
                .get("symbol")
                .map(|s| s.chars().next().unwrap_or('*'))
                .unwrap_or('*');
            Some((sym, "cyan"))
        }
        _ => None,
    };
    if let Some((ch, default_color)) = glyph {
        let color = params
            .get("color")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(default_color);
        // Skip non-color template names like "organic color".
        let color = if is_color_template(&color.to_ascii_lowercase()) {
            color
        } else {
            default_color
        };
        out.push_str(&format!(
            "!colspan=\"2\"| <span c=\"{color}\">{ch}</span> {name}\n"
        ));
    } else {
        out.push_str(&format!("!colspan=\"2\"| {name}\n"));
    }

    let mut push_row = |label: &str, value: &str| {
        let value = value.trim();
        if value.is_empty() {
            return;
        }
        out.push_str("|-\n");
        out.push_str(&format!("| '''{label}''' || {value}\n"));
    };

    // Ordered fields with wiki-facing labels.
    const FIELDS: &[(&str, &str)] = &[
        ("name", "Name"),
        ("base", "Base item"),
        ("appearance", "Appearance"),
        ("smalldmg", "Damage vs. small"),
        ("largedmg", "Damage vs. large"),
        ("tohit", "To-hit bonus"),
        ("to-hit", "To-hit bonus"),
        ("bonusversus", "Bonus versus"),
        ("damage", "Damage"),
        ("skillraw", "Weapon skill"),
        ("skill", "Weapon skill"),
        ("size", "Size"),
        ("affiliation", "Affiliation"),
        ("whencarried", "When carried"),
        ("whenwielded", "When wielded"),
        ("wheninvoked", "When invoked"),
        ("difficulty", "Difficulty"),
        ("attacks", "Attacks"),
        ("level", "Level"),
        ("experience", "Experience"),
        ("speed", "Speed"),
        ("AC", "AC"),
        ("MR", "MR"),
        ("align", "Align"),
        ("frequency", "Frequency"),
        ("genocidable", "Genocidable"),
        ("cost", "Base price"),
        ("weight", "Weight"),
        ("nutr", "Nutrition"),
        ("material", "Material"),
        ("resistances", "Resistances"),
        ("resistances conveyed", "Resistances conveyed"),
    ];

    // Template defaults for artifact weapons when params are omitted.
    let mut effective = params.clone();
    if kind == "artifact weapon" {
        let base = effective.get("base").cloned().unwrap_or_default();
        effective.entry("bonusversus".into()).or_insert_with(|| "''(any)''".into());
        effective.entry("size".into()).or_insert_with(|| "one-handed".into());
        effective
            .entry("skill".into())
            .or_insert_with(|| base.clone());
        effective
            .entry("whencarried".into())
            .or_insert_with(|| "''(none)''".into());
        effective
            .entry("wheninvoked".into())
            .or_insert_with(|| "''(none)''".into());
        if !effective.contains_key("whenwielded") {
            effective.insert("whenwielded".into(), "''(none)''".into());
        }
    }
    // Wiki defaults for common item infoboxes.
    match kind {
        "potion" => {
            effective
                .entry("appearance".into())
                .or_insert_with(|| "[[Randomised appearance|random]]".into());
            effective
                .entry("weight".into())
                .or_insert_with(|| "20".into());
        }
        "amulet" => {
            effective
                .entry("appearance".into())
                .or_insert_with(|| "[[Randomised appearance|random]]".into());
            effective
                .entry("cost".into())
                .or_insert_with(|| "150".into());
            effective
                .entry("weight".into())
                .or_insert_with(|| "20".into());
        }
        "scroll" => {
            effective
                .entry("appearance".into())
                .or_insert_with(|| "[[Randomised appearance|random]]".into());
            effective
                .entry("weight".into())
                .or_insert_with(|| "5".into());
        }
        "ring" => {
            effective
                .entry("appearance".into())
                .or_insert_with(|| "[[Randomised appearance|random]]".into());
            effective
                .entry("weight".into())
                .or_insert_with(|| "3".into());
        }
        "wand" => {
            effective
                .entry("weight".into())
                .or_insert_with(|| "7".into());
        }
        "spellbook" => {
            effective
                .entry("appearance".into())
                .or_insert_with(|| "[[Randomised appearance|random]]".into());
            effective
                .entry("weight".into())
                .or_insert_with(|| "50".into());
            if let Some(level) = effective.get("level").cloned() {
                if let Ok(lvl) = level.trim().parse::<i64>() {
                    effective
                        .entry("cost".into())
                        .or_insert_with(|| (100 * lvl).to_string());
                    effective
                        .entry("turns".into())
                        .or_insert_with(|| "1".into());
                    // Template:spellbook ink range: 5*level … 10*level-1
                    effective.entry("ink".into()).or_insert_with(|| {
                        format!("{}–{}", 5 * lvl, 10 * lvl - 1)
                    });
                    effective
                        .entry("power".into())
                        .or_insert_with(|| format!("{} [[power|Pw]]", 5 * lvl));
                }
            }
        }
        "item" => {
            // Template:item defaults appearance to the item name when omitted.
            if !effective.contains_key("appearance") {
                if let Some(n) = effective.get("name").cloned() {
                    effective.insert("appearance".into(), n);
                } else if let Some(t) = page_title {
                    effective.insert("appearance".into(), t.to_string());
                }
            }
        }
        _ => {}
    }

    // Extra fields beyond the shared weapon/monster set.
    const EXTRA: &[(&str, &str)] = &[
        ("abundance", "Abundance"),
        ("ink", "Ink to write"),
        ("type", "Type"),
        ("maxcharges", "Maximum charges"),
        ("turns", "Turns"),
        ("nutrition", "Nutrition"),
        ("conduct", "Conduct"),
        ("power", "Power cost"),
        ("direction", "Direction"),
        ("equiv", "Equivalent"),
        ("role", "Special for"),
    ];

    let has_skillraw = effective.contains_key("skillraw");
    let field_iter = FIELDS.iter().chain(EXTRA.iter());
    for (key, label) in field_iter {
        // Prefer skillraw over skill when both exist.
        if *key == "skill" && has_skillraw {
            continue;
        }
        if *key == "name" && kind.contains("artifact") {
            // Artifact tables lead with the title row already.
            continue;
        }
        // Spellbook: "turns" means turns-to-read; comestible: turns-to-eat.
        let label = match (*key, kind) {
            ("turns", "spellbook") => "Turns to read",
            ("turns", "comestible") => "Turns to eat",
            ("type", "spellbook") => "Spell type",
            ("type", "wand") => "Type",
            _ => *label,
        };
        let Some(raw) = effective.get(*key) else {
            continue;
        };
        let mut v = flatten_templates_shallow(raw, templates, depth + 1, page_title);
        v = clean_infobox_value(&v);
        if v.is_empty() {
            continue;
        }
        v = match *key {
            "cost" if !v.to_ascii_lowercase().contains("zm") => {
                format!("{v} [[Zorkmid|zm]]")
            }
            "weight" if !v.contains('[') => format!("[[weight|{v}]]"),
            "material" | "base" if !v.contains('[') => format!("[[{v}]]"),
            "skill" | "skillraw" if !v.contains('[') => format!("[[{v}]]"),
            "ink" if !v.contains('[') => format!("[[Magic marker|{v}]]"),
            "nutrition" | "nutr" if !v.contains('[') => format!("[[Nutrition|{v}]]"),
            "abundance" if !v.contains('[') => format!("[[spellbook#Generation|{v}]]"),
            "role" if !v.contains('[') => format!("[[{v}]]"),
            "type" if kind == "spellbook" && !v.contains('[') => {
                format!("[[{v} spells|{v}]]")
            }
            _ => v,
        };
        push_row(label, &v);
    }

    // Item boxes that declare muse= (and potions by default) show monster-use.
    let muse = params.get("muse").map(|s| s.as_str()).unwrap_or("");
    if kind == "potion" || kind == "scroll" || kind == "wand" || params.contains_key("muse")
    {
        let text = match muse.trim() {
            "misc" => "''May be used by monsters as [[Miscellaneous item|misc items]].''",
            "def" => "''May be used [[defensive item|defensively]] by monsters.''",
            "off" => "''May be used [[offensive item|offensively]] by monsters.''",
            "" if kind == "potion" || kind == "scroll" || kind == "wand" => {
                "''Will not be used by monsters.''"
            }
            "" => "",
            _ => "''Will not be used by monsters.''",
        };
        if !text.is_empty() {
            push_row("Monster use", text);
        }
    }

    if let Some(attrs) = params.get("attributes") {
        let rendered = flatten_templates_shallow(attrs, templates, depth + 1, page_title);
        let rendered = clean_infobox_value(&rendered);
        if !rendered.is_empty() {
            push_row("Attributes", &rendered);
        }
    }

    out.push_str("|}\n");
    out
}

fn clean_infobox_value(s: &str) -> String {
    let mut s = s.to_string();
    // HTML lists from artifact templates → comma-separated wiki text.
    s = re(&INF_UL_RE, r"(?is)</?ul>|</?ol>")
        .replace_all(&s, "")
        .into_owned();
    s = re(&INF_LI_OPEN_RE, r"(?is)<li[^>]*>")
        .replace_all(&s, "")
        .into_owned();
    s = re(&INF_LI_CLOSE_RE, r"(?is)</li>")
        .replace_all(&s, ", ")
        .into_owned();
    s = re(&INF_SMALL_RE, r"(?is)</?small>")
        .replace_all(&s, "")
        .into_owned();
    s = re(&INF_NOWIKI_RE, r"(?is)<nowiki>|</nowiki>")
        .replace_all(&s, "")
        .into_owned();
    // Collapse leftover real HTML tags; keep NetHack placeholders like
    // <an object/objects> (see strip_html_tags).
    s = strip_html_tags(&s);
    while s.contains("  ") {
        s = s.replace("  ", " ");
    }
    s = s.replace(" ,", ",");
    s.trim().trim_end_matches(',').trim().to_string()
}

fn format_version_note(
    kind: &str,
    params: &HashMap<String, String>,
    templates: &HashMap<String, String>,
    depth: u8,
    page_title: Option<&str>,
) -> String {
    let version = params
        .get("1")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown version");
    let body = params.get("2").cloned().unwrap_or_default();
    let body = flatten_templates_shallow(&body, templates, depth + 1, page_title);
    let body = body.trim();
    let label = match kind {
        "recent" => "recent",
        _ => "upcoming",
    };
    // Fence parsed into Block::Callout (indented box) by parse_blocks.
    format!("\n<<<nw:{label}|{version}\n{body}\n>>>\n")
}

fn format_attributes(params: &HashMap<String, String>) -> String {
    let intro = params.get("1").cloned().unwrap_or_default();
    let mut flags: Vec<String> = params
        .iter()
        .filter(|(k, v)| {
            *k != "1"
                && *k != "="
                && (v.as_str() == "1"
                    || v.eq_ignore_ascii_case("yes")
                    || v.eq_ignore_ascii_case("true"))
        })
        .map(|(k, _)| k.clone())
        .collect();
    flags.sort();
    if flags.is_empty() {
        return intro;
    }
    if intro.is_empty() {
        format!("({})", flags.join(", "))
    } else {
        let intro = intro.trim_end_matches(':').trim();
        format!("{intro}: {}", flags.join(", "))
    }
}

fn preprocess(raw: &str) -> String {
    let mut s = raw.replace("\r\n", "\n").replace('\r', "\n");
    s = re(&COMMENT_RE, r"(?s)<!--.*?-->").replace_all(&s, "").into_owned();
    // Self-closing `<ref name="…" />` must win over the paired form: otherwise
    // `<ref …/>` is treated as an opener and `.*?` eats through to a later
    // `</ref>`, deleting most of the page (Minetown outline collapse).
    s = re(&REF_RE, r"(?is)<ref\b[^>]*/>|<ref\b[^>]*>.*?</ref>")
        .replace_all(&s, "")
        .into_owned();
    // Labeled Section Transclusion markers (Spellbook tables) — wiki chrome only.
    s = re(
        &SECTION_TAG_RE,
        r#"(?is)<section\b[^>]*/?>|</section\s*>"#,
    )
    .replace_all(&s, "")
    .into_owned();
    // SimpleTabs extension chrome — keep panel text, drop the tags.
    s = re(
        &SIMPLETABS_TAG_RE,
        r"(?is)</?simpletabs\b[^>]*>",
    )
    .replace_all(&s, "")
    .into_owned();
    // MediaWiki allows newlines inside `[[…]]`; collapse so line-oriented
    // block parsing does not tear Wikipedia:/File: captions mid-link.
    s = collapse_wikilink_newlines(&s);
    // Drop category / file / image links (balanced — captions often nest
    // `[[Minetown]]` etc.; a `[^\]]*` regex left orphan `]].` tails).
    s = strip_media_and_category_links(&s);
    // Footnote dumps aren't useful in a terminal reader — drop the section
    // and any bare <references/> tags ({{refsrc}} is already suppressed).
    s = strip_references_sections(&s);
    s = re(
        &REFERENCES_TAG_RE,
        r"(?is)<references\b[^>]*(?:/>|>.*?</references>)",
    )
    .replace_all(&s, "")
    .into_owned();
    s
}

/// Replace newlines inside `[[…]]` with spaces so links survive line splitting.
fn collapse_wikilink_newlines(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '[' && i + 1 < chars.len() && chars[i + 1] == '[' {
            if let Some((end, inner)) = find_wiki_link(&chars, i + 2) {
                out.push_str("[[");
                for c in inner.chars() {
                    out.push(if c == '\n' { ' ' } else { c });
                }
                out.push_str("]]");
                i = end;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Remove `[[Category:…]]` / `[[File:…]]` / `[[Image:…]]` / `[[Commons:…]]`
/// with nesting-aware `[[…]]` matching (captions may contain further links).
fn strip_media_and_category_links(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '[' && i + 1 < chars.len() && chars[i + 1] == '[' {
            if let Some((end, inner)) = find_wiki_link(&chars, i + 2) {
                let target = inner.split('|').next().unwrap_or("").trim();
                let target_lc = target.trim_start_matches(':').to_ascii_lowercase();
                if target_lc.starts_with("category:")
                    || target_lc.starts_with("file:")
                    || target_lc.starts_with("image:")
                    || target_lc.starts_with("commons:")
                    || target_lc.starts_with("media:")
                {
                    i = end;
                    continue;
                }
                out.extend(chars[i..end].iter().copied());
                i = end;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Remove `==References==` (any heading level) through the next heading of
/// equal or higher rank, or EOF. Keeps later sections like External links.
fn strip_references_sections(text: &str) -> String {
    // No backrefs in `regex` — accept ==…== style and confirm via parse_heading.
    let heading_re = re(
        &REFERENCES_HEADING_RE,
        r"(?im)^={2,6}\s*References\s*={2,6}\s*$",
    );
    let mut out = String::with_capacity(text.len());
    let mut last = 0usize;
    for m in heading_re.find_iter(text) {
        let line = m.as_str().trim();
        let Some((level, title)) = parse_heading(line) else {
            continue;
        };
        if !title.eq_ignore_ascii_case("References") {
            continue;
        }
        out.push_str(&text[last..m.start()]);
        // End at the next heading with level <= this References heading.
        let rest = &text[m.end()..];
        let mut end_rel = rest.len();
        let mut offset = 0usize;
        for line in rest.split_inclusive('\n') {
            let t = line.trim_end_matches(['\r', '\n']).trim();
            if let Some((lvl, _)) = parse_heading(t) {
                if lvl <= level {
                    end_rel = offset;
                    break;
                }
            }
            offset += line.len();
        }
        last = m.end() + end_rel;
    }
    out.push_str(&text[last..]);
    out
}

fn protect_nowiki(text: &str) -> String {
    re(&NOWIKI_BLOCK_RE, r"(?is)<nowiki>(.*?)</nowiki>")
        .replace_all(text, |caps: &regex::Captures| {
            // Replace singles before doubles would be wrong the other way;
            // doubles first, then leftover singles (Drowning water `}` glyph).
            caps[1]
                .replace('|', &NOWIKI_PIPE.to_string())
                .replace("{{", &NOWIKI_LBRACE.to_string())
                .replace("}}", &NOWIKI_RBRACE.to_string())
                .replace('{', &NOWIKI_LCURLY.to_string())
                .replace('}', &NOWIKI_RCURLY.to_string())
        })
        .into_owned()
}

fn restore_nowiki_placeholders(text: &str) -> String {
    text.replace(NOWIKI_PIPE, "|")
        .replace(NOWIKI_LBRACE, "{{")
        .replace(NOWIKI_RBRACE, "}}")
        .replace(NOWIKI_LCURLY, "{")
        .replace(NOWIKI_RCURLY, "}")
}

fn restore_nowiki_char(ch: char) -> char {
    match ch {
        NOWIKI_PIPE => '|',
        NOWIKI_LBRACE | NOWIKI_LCURLY => '{',
        NOWIKI_RBRACE | NOWIKI_RCURLY => '}',
        c => c,
    }
}

/// Expand NetHackWiki `<div class="ttymap"><replacecharsblock>…</replacecharsblock></div>`
/// into a colored `<pre class="ttymap">` with legend substitutions applied.
fn expand_ttymaps(
    text: &str,
    templates: &HashMap<String, String>,
    page_title: Option<&str>,
    mut legend_misses: Option<&mut Vec<TtymapLegendMiss>>,
) -> String {
    re(
        &TTYMAP_RE,
        r#"(?is)(?:<div\b[^>]*\bclass="ttymap"[^>]*>\s*)?<replacecharsblock\b([^>]*)>(.*?)</replacecharsblock>(?:\s*</div>)?"#,
    )
    .replace_all(text, |caps: &regex::Captures| {
        let rules = replacechars_rules_attr(&caps[1]);
        format!(
            "\n{}\n",
            render_replacechars_block(
                &caps[2],
                rules.as_deref(),
                templates,
                page_title,
                legend_misses.as_deref_mut(),
            )
        )
    })
    .into_owned()
}

/// Hoist one-cell floatright map + caption tables out of `{|…|}` so the
/// `<pre class="ttymap">` keeps its line structure (table continuations would
/// otherwise join map rows with spaces).
fn unwrap_float_map_tables(text: &str) -> String {
    re(
        &FLOAT_MAP_TABLE_RE,
        r#"(?is)\{\|[^\n]*\n\|\s*<pre class="ttymap">\n?(.*?)</pre>\s*\n\|-\n\|([^\n]+)\n\|\}"#,
    )
    .replace_all(text, |caps: &regex::Captures| {
        let map = &caps[1];
        let caption = caps[2].trim();
        if caption.is_empty() {
            format!("\n<pre class=\"ttymap\">\n{map}</pre>\n")
        } else {
            format!("\n<pre class=\"ttymap\">\n{map}</pre>\n\n{caption}\n")
        }
    })
    .into_owned()
}

static TTYSCREEN_DIV_RE: OnceLock<Regex> = OnceLock::new();

/// Peel color-template and `ttyscreen`/`ttymap` div wrappers off expanded maps.
fn unwrap_ttymap_chrome(text: &str) -> String {
    let s = unwrap_color_wrapped_payload(text, "<pre class=\"ttymap\">");
    unwrap_tty_map_divs(&s)
}

/// `{{lightgray|<replacecharsblock>…}}` → the block alone (before expand).
fn unwrap_color_wrapped_replacechars(text: &str) -> String {
    unwrap_color_wrapped_payload(text, "<replacecharsblock")
}

/// If a color template's payload contains `marker`, emit the payload only.
///
/// Used both before expand (`replacecharsblock`) and after (`<pre class="ttymap">`).
/// Color flatten HTML-escapes its argument, which destroys maps.
///
/// Must not use brace-balanced scanning: map water tiles are literal `}}`, and
/// expanded `<span>}}</span>` runs look like template closers (Drowning).
fn unwrap_color_wrapped_payload(text: &str, marker: &str) -> String {
    let close_tag = if marker.starts_with("<replacecharsblock") {
        "</replacecharsblock>"
    } else if marker.starts_with("<pre") {
        "</pre>"
    } else {
        return text.to_string();
    };
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < text.len() {
        if let Some((end, payload)) = try_unwrap_color_map_at(text, i, marker, close_tag) {
            out.push('\n');
            out.push_str(payload.trim());
            out.push('\n');
            i = end;
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// `{{lightgray|…<marker>…</close>…}}` → `(end_after_close_braces, payload_after_pipe)`.
fn try_unwrap_color_map_at<'a>(
    text: &'a str,
    i: usize,
    marker: &str,
    close_tag: &str,
) -> Option<(usize, &'a str)> {
    if !text[i..].starts_with("{{") {
        return None;
    }
    let after = i + 2;
    let pipe_rel = text[after..].find('|')?;
    let name = text[after..after + pipe_rel].trim();
    if name.is_empty() || name.contains('{') || name.contains('}') {
        return None;
    }
    let name_lc = normalize_title(name).to_ascii_lowercase();
    if !(is_color_template(&name_lc) || name_lc == "color" || name_lc == "colour") {
        return None;
    }
    let payload_start = after + pipe_rel + 1;
    let marker_rel = text[payload_start..].find(marker)?;
    let marker_at = payload_start + marker_rel;
    let open_gt = text[marker_at..].find('>')? + marker_at + 1;
    let close_rel = find_ascii_ci(&text[open_gt..], close_tag)?;
    let after_close = open_gt + close_rel + close_tag.len();
    let mut j = after_close;
    while j < text.len() && text.as_bytes()[j].is_ascii_whitespace() {
        j += 1;
    }
    if !text[j..].starts_with("}}") {
        return None;
    }
    Some((j + 2, &text[payload_start..after_close]))
}

fn find_ascii_ci(haystack: &str, needle: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return None;
    }
    for i in 0..=h.len() - n.len() {
        if h[i..i + n.len()]
            .iter()
            .zip(n.iter())
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
        {
            return Some(i);
        }
    }
    None
}

/// `<div class=ttyscreen>…<pre class="ttymap">…</pre>…</div>` → the `<pre>`.
fn unwrap_tty_map_divs(text: &str) -> String {
    re(
        &TTYSCREEN_DIV_RE,
        r#"(?is)<div\b[^>]*\bclass\s*=\s*(?:["']?)(?:ttyscreen|ttymap)(?:["']?)[^>]*>\s*(<pre class="ttymap">[\s\S]*?</pre>)\s*</div>"#,
    )
    .replace_all(text, "\n$1\n")
    .into_owned()
}

static CAPTION_MAP_RE: OnceLock<Regex> = OnceLock::new();

/// `{{caption|{{drawbridgeradius}}|text}}` → map `<pre>` + caption paragraph.
///
/// Template:Caption wraps the map in caption/captioninner/captiontext divs;
/// leave those and parse_blocks treats the whole thing as one broken paragraph.
fn unwrap_caption_around_ttymap(text: &str) -> String {
    re(
        &CAPTION_MAP_RE,
        r#"(?is)<div\b[^>]*\bcaption\b[^>]*>\s*(?:<div\b[^>]*>\s*)?(<pre class="ttymap">[\s\S]*?</pre>)\s*(?:<div\b[^>]*\bcaptiontext\b[^>]*>([\s\S]*?)</div>)?\s*(?:</div>\s*)*</div>"#,
    )
    .replace_all(text, |caps: &regex::Captures| {
        let map = &caps[1];
        let caption = caps
            .get(2)
            .map(|m| m.as_str().trim())
            .unwrap_or("");
        if caption.is_empty() {
            format!("\n{map}\n")
        } else {
            format!("\n{map}\n\n{caption}\n")
        }
    })
    .into_owned()
}

fn replacechars_rules_attr(attrs: &str) -> Option<String> {
    re(
        &TTYMAP_RULES_RE,
        r#"(?i)\brules\s*=\s*(?:"([^"]*)"|'([^']*)'|(\S+))"#,
    )
    .captures(attrs)
    .and_then(|c| {
        c.get(1)
            .or_else(|| c.get(2))
            .or_else(|| c.get(3))
            .map(|m| m.as_str().to_string())
    })
}

fn map_glyph(ch: char, color: &str) -> MapGlyph {
    MapGlyph {
        ch,
        color: Some(color.to_string()),
    }
}

/// Default glyph+color map from [[Template:ttymap]] (des-file style maps).
/// Keys are strings so multi-character replacements (e.g. `grave`) share the same path.
fn ttymap_default_legend() -> HashMap<String, Vec<MapGlyph>> {
    [
        ("^", vec![map_glyph('^', "brightmagenta")]),
        (">", vec![map_glyph('>', "lightgray")]),
        ("<", vec![map_glyph('<', "lightgray")]),
        ("_", vec![map_glyph('_', "lightgray")]),
        (" ", vec![map_glyph(' ', "black")]),
        ("|", vec![map_glyph('|', "lightgray")]),
        ("+", vec![map_glyph('+', "brown")]),
        ("A", vec![map_glyph(' ', "black")]),
        ("B", vec![map_glyph('.', "lightgray")]),
        ("C", vec![map_glyph('#', "lightgray")]),
        ("S", vec![map_glyph('S', "brown")]),
        ("H", vec![map_glyph('H', "lightgray")]),
        ("{", vec![map_glyph('{', "brightblue")]),
        ("\\", vec![map_glyph('\\', "yellow")]),
        ("K", vec![map_glyph('#', "lightgray")]),
        ("}", vec![map_glyph('}', "blue")]),
        ("P", vec![map_glyph('}', "blue")]),
        ("L", vec![map_glyph('}', "red")]),
        ("I", vec![map_glyph('.', "cyan")]),
        ("W", vec![map_glyph('}', "blue")]),
        ("T", vec![map_glyph('#', "green")]),
        ("F", vec![map_glyph('#', "cyan")]),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect()
}

fn render_replacechars_block(
    inner: &str,
    rules: Option<&str>,
    templates: &HashMap<String, String>,
    page_title: Option<&str>,
    mut legend_misses: Option<&mut Vec<TtymapLegendMiss>>,
) -> String {
    let use_ttymap_defaults = matches!(
        rules.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("ttymap")
    );
    let mut legend = if use_ttymap_defaults {
        ttymap_default_legend()
    } else {
        HashMap::new()
    };
    // From `default={{lightgray|$1}}` (or rules=ttymap): color for unmatched chars.
    let mut fallback_color: Option<String> = if use_ttymap_defaults {
        Some("lightgray".into())
    } else {
        None
    };
    let mut map_rows: Vec<Vec<MapGlyph>> = Vec::new();
    let mut in_map = false;
    // Only a blank line *after page-local legend entries* starts the map.
    // Seeded rules=ttymap defaults must not count — a leading newline right
    // after <replacecharsblock> would otherwise skip local overrides.
    let mut saw_local_legend = false;

    for line in inner.lines() {
        if !in_map {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                if saw_local_legend {
                    in_map = true;
                }
                continue;
            }
            // Legend: key=value where key may be multi-char (`grave=…`), a
            // single space (` ={{black|&nbsp;}}` → trim yields `=…`), or the
            // equals character itself (`=={{purple|-}}` → key "=", not space).
            if let Some((key_part, rhs)) = trimmed.split_once('=') {
                let (key, rhs) = if key_part.is_empty() {
                    if let Some(rest) = rhs.strip_prefix('=') {
                        // `==RHS` → key is '=' (Moloch's Sanctum divider).
                        ("=".to_string(), rest)
                    } else {
                        // ` =RHS` trimmed to `=RHS` → space key.
                        (" ".to_string(), rhs)
                    }
                } else {
                    (key_part.to_string(), rhs)
                };
                let key_lc = key.to_ascii_lowercase();
                // Meta directives from MediaWiki ReplaceChars (not map keys).
                if key_lc == "newline" {
                    // Wiki HTML uses <br>; we always emit real newlines.
                    saw_local_legend = true;
                    continue;
                }
                if key_lc == "default" {
                    // `default={{lightgray|$1}}` → unmatched chars keep themselves, colored.
                    if let Some(color) = ttymap_default_color(rhs) {
                        fallback_color = Some(color);
                    }
                    saw_local_legend = true;
                    continue;
                }
                if let Some(glyphs) = ttymap_entry_glyphs(rhs, templates) {
                    legend.insert(key, glyphs);
                    saw_local_legend = true;
                    continue;
                }
                // Unresolved legend RHS: record for audit, stay in legend mode
                // (don't dump the rest of the legend into the map).
                if let Some(out) = legend_misses.as_deref_mut() {
                    out.push(TtymapLegendMiss {
                        page: page_title.unwrap_or("(unknown)").to_string(),
                        key: key.clone(),
                        rhs: rhs.to_string(),
                        kind: TtymapLegendMiss::classify_rhs(rhs),
                    });
                }
                saw_local_legend = true;
                continue;
            }
            // Non-legend content starts the map (no blank separator).
            in_map = true;
            map_rows.push(apply_ttymap_legend(line, &legend, fallback_color.as_deref()));
        } else {
            map_rows.push(apply_ttymap_legend(line, &legend, fallback_color.as_deref()));
        }
    }

    // Colored pre; parse_blocks turns this into Block::TtyMap.
    let mut body = String::new();
    for row in &map_rows {
        body.push_str(&emit_ttymap_row(row));
        body.push('\n');
    }
    format!("<pre class=\"ttymap\">\n{body}</pre>")
}

/// Extract the color name from a ReplaceChars `default={{color|$1}}` RHS.
fn ttymap_default_color(rhs: &str) -> Option<String> {
    let s = rhs.trim();
    if s.starts_with("{{") {
        if let Some((_, inner)) = find_balanced_str(s, 2) {
            let name = inner.split('|').next().unwrap_or(inner).trim();
            let name_lc = name.to_ascii_lowercase();
            if is_color_template(&name_lc) || name_lc == "color" || name_lc == "colour" {
                return Some(name_lc);
            }
        }
    }
    None
}

fn emit_ttymap_row(row: &[MapGlyph]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < row.len() {
        let color = row[i].color.as_deref();
        let mut text = String::new();
        while i < row.len() && row[i].color.as_deref() == color {
            text.push(row[i].ch);
            i += 1;
        }
        let escaped = text
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        match color {
            Some(c) => out.push_str(&format!("<span c=\"{c}\">{escaped}</span>")),
            None => out.push_str(&escaped),
        }
    }
    out
}

/// Parse a legend RHS into one or more glyphs.
/// Supports multi-glyph labels such as
/// `[[graveyard|{{white|g}}{{white|r}}{{white|a}}{{white|v}}{{white|e}}]]`
/// and `{{monsym|oracle}}`.
fn ttymap_entry_glyphs(
    rhs: &str,
    templates: &HashMap<String, String>,
) -> Option<Vec<MapGlyph>> {
    let mut s = rhs.trim().to_string();
    // Keep nowiki `}` / `{` placeholders so `{{blue|<nowiki>}</nowiki>}}` is
    // not re-parsed as empty `{{blue|}}` + leftover `}`. Restore per glyph.
    while s.starts_with("[[") && s.ends_with("]]") && s.len() > 4 {
        let inner = s[2..s.len() - 2].to_string();
        s = inner
            .split_once('|')
            .map(|(_, l)| l.to_string())
            .unwrap_or(inner);
        s = s.trim().to_string();
    }
    if s.is_empty() {
        return None;
    }

    let mut glyphs = Vec::new();
    let mut pos = 0;
    while pos < s.len() {
        // Vibrating square (etc.): HTML legend entries like
        // `<span class="nhsym clr-orange" title="…">.</span>`.
        if let Some((end, color, inner)) = parse_nhsym_span(&s[pos..]) {
            let decoded = decode_basic_entities(&inner);
            let text = if decoded.chars().any(|c| !c.is_whitespace()) {
                decoded.trim().to_string()
            } else {
                decoded
            };
            if text.is_empty() {
                return None;
            }
            for ch in text.chars() {
                glyphs.push(MapGlyph {
                    ch: restore_nowiki_char(ch),
                    color: color.clone(),
                });
            }
            pos += end;
            continue;
        }
        if s[pos..].starts_with("{{") {
            if let Some((end, inner)) = find_balanced_str(&s, pos + 2) {
                let (name, rest) = match inner.split_once('|') {
                    Some((n, r)) => (n.trim(), r),
                    None => (inner.trim(), ""),
                };
                let name_lc = name.to_ascii_lowercase();
                if name_lc == "monsym" || name_lc == "monsymlink" || name_lc == "msl" {
                    let mon = rest.split('|').next().unwrap_or("").trim();
                    if let Some(body) = lookup_monsym_body(mon, templates, 0) {
                        if let Some(nested) = ttymap_entry_glyphs(&body, templates) {
                            glyphs.extend(nested);
                            pos = end;
                            continue;
                        }
                    }
                    // Fallback: keep a single '@'-like placeholder rather than
                    // spelling out "monsym|…".
                    glyphs.push(MapGlyph {
                        ch: '@',
                        color: Some("brightblue".into()),
                    });
                    pos = end;
                    continue;
                }
                if name_lc == "mcsl" || name_lc == "monclass" || name_lc == "monclasssym" {
                    // Monster-class letter (G, h, …) — NetHack paints these brown.
                    let class = rest.split('|').next().unwrap_or("").trim();
                    let ch = class.chars().next().filter(|c| !c.is_whitespace()).unwrap_or('?');
                    glyphs.push(MapGlyph {
                        ch,
                        color: Some("brown".into()),
                    });
                    pos = end;
                    continue;
                }
                // {{!}} / {{=}} inside legends (e.g. {{purple|{{!}}}} → colored '|').
                if name_lc == "!" {
                    glyphs.push(MapGlyph {
                        ch: '|',
                        color: None,
                    });
                    pos = end;
                    continue;
                }
                if name_lc == "=" {
                    glyphs.push(MapGlyph {
                        ch: '=',
                        color: None,
                    });
                    pos = end;
                    continue;
                }
                if is_color_template(&name_lc) || name_lc == "color" || name_lc == "colour" {
                    // Nested color / further templates inside the payload.
                    if rest.trim_start().starts_with("{{") || rest.trim_start().starts_with("[[")
                    {
                        if let Some(nested) = ttymap_entry_glyphs(rest, templates) {
                            for mut g in nested {
                                if g.color.is_none() {
                                    g.color = Some(name_lc.clone());
                                }
                                glyphs.push(g);
                            }
                            pos = end;
                            continue;
                        }
                    }
                    // Keep intentional space glyphs (`{{white| }}`); only trim
                    // when there is non-whitespace content.
                    let decoded = decode_basic_entities(rest);
                    let text = if decoded.chars().any(|c| !c.is_whitespace()) {
                        decoded.trim().to_string()
                    } else {
                        decoded
                    };
                    if text.is_empty() {
                        // MediaWiki idiom `{{blue|}}}`: empty arg + extra `}` is
                        // the water/moat glyph. find_balanced ate `{{blue|}}`.
                        if s[end..].starts_with('}') {
                            glyphs.push(MapGlyph {
                                ch: '}',
                                color: Some(name_lc.clone()),
                            });
                            pos = end + 1;
                            continue;
                        }
                        return None;
                    }
                    for ch in text.chars() {
                        glyphs.push(MapGlyph {
                            ch: restore_nowiki_char(ch),
                            color: Some(name_lc.clone()),
                        });
                    }
                    pos = end;
                    continue;
                }
                // Unknown template — do not dump its wikitext into the map.
                return None;
            }
        }
        if s[pos..].starts_with('&') {
            if let Some(semi) = s[pos..].find(';') {
                let ent = &s[pos..pos + semi + 1];
                let decoded = decode_basic_entities(ent);
                if decoded.is_empty() || decoded == ent {
                    // Unknown entity — emit '&' and keep scanning.
                    glyphs.push(MapGlyph {
                        ch: '&',
                        color: None,
                    });
                    pos += 1;
                    continue;
                }
                for ch in decoded.chars() {
                    glyphs.push(MapGlyph {
                        ch: restore_nowiki_char(ch),
                        color: None,
                    });
                }
                pos += semi + 1;
                continue;
            }
        }
        let ch = s[pos..].chars().next()?;
        glyphs.push(MapGlyph {
            ch: restore_nowiki_char(ch),
            color: None,
        });
        pos += ch.len_utf8();
    }
    if glyphs.is_empty() {
        None
    } else {
        Some(glyphs)
    }
}

/// Colored legend RHS span → (end, color, inner).
///
/// Handles both wiki HTML (`class="nhsym clr-orange"`) and our flatten output
/// (`<span c="red">#</span>` from `{{red|#}}` after template expand).
fn parse_nhsym_span(s: &str) -> Option<(usize, Option<String>, String)> {
    static NHSYM_SPAN_RE: OnceLock<Regex> = OnceLock::new();
    let re = NHSYM_SPAN_RE.get_or_init(|| {
        Regex::new(r#"(?is)^<span\b([^>]*)>(.*?)</span>"#).expect("nhsym span")
    });
    let caps = re.captures(s)?;
    let end = caps.get(0)?.end();
    let color = span_color_from_attrs(&caps[1]);
    Some((end, color, caps[2].to_string()))
}

fn span_color_from_attrs(attrs: &str) -> Option<String> {
    static C_ATTR_RE: OnceLock<Regex> = OnceLock::new();
    static CLASS_RE: OnceLock<Regex> = OnceLock::new();
    // Our color-template emit: <span c="red">
    let c_re = C_ATTR_RE.get_or_init(|| {
        Regex::new(r#"(?i)\bc\s*=\s*["']([^"']+)["']"#).expect("span c=")
    });
    if let Some(caps) = c_re.captures(attrs) {
        let c = caps[1].trim().to_ascii_lowercase();
        if !c.is_empty() {
            return Some(c);
        }
    }
    // Wiki nhsym: class="nhsym clr-orange"
    let class_re = CLASS_RE.get_or_init(|| {
        Regex::new(r#"(?i)class\s*=\s*["']([^"']*)["']"#).expect("nhsym class")
    });
    let caps = class_re.captures(attrs)?;
    for part in caps[1].split_whitespace() {
        if let Some(clr) = part.strip_prefix("clr-") {
            let c = clr.to_ascii_lowercase();
            if !c.is_empty() {
                return Some(c);
            }
        }
    }
    None
}

fn apply_ttymap_legend(
    line: &str,
    legend: &HashMap<String, Vec<MapGlyph>>,
    fallback_color: Option<&str>,
) -> Vec<MapGlyph> {
    // Longest key first so `grave` wins over single-letter keys.
    let mut keys: Vec<&String> = legend.keys().collect();
    keys.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));

    let mut out = Vec::new();
    let mut pos = 0;
    while pos < line.len() {
        let mut matched = false;
        for key in &keys {
            if key.is_empty() {
                continue;
            }
            if line[pos..].starts_with(key.as_str()) {
                out.extend(legend.get(*key).into_iter().flatten().cloned());
                pos += key.len();
                matched = true;
                break;
            }
        }
        if !matched {
            let ch = line[pos..].chars().next().unwrap();
            out.push(MapGlyph {
                ch,
                color: fallback_color.map(|c| c.to_string()),
            });
            pos += ch.len_utf8();
        }
    }
    out
}

fn decode_basic_entities(s: &str) -> String {
    let mut out = s
        .replace("&nbsp;", " ")
        .replace("&ensp;", " ")
        .replace("&emsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&ndash;", "–")
        .replace("&mdash;", "—")
        .replace("&minus;", "−")
        .replace("&plusmn;", "±")
        .replace("&le;", "≤")
        .replace("&ge;", "≥")
        .replace("&ne;", "≠")
        .replace("&times;", "×")
        .replace("&hellip;", "…")
        .replace("&#124;", "|")
        .replace("&#125;", "}")
        .replace("&#123;", "{");
    // Numeric &#NNN; / &#xHH;
    while let Some(start) = out.find("&#") {
        let rest = &out[start + 2..];
        let (end_rel, ch) = if let Some(hex) = rest.strip_prefix('x').or_else(|| rest.strip_prefix('X'))
        {
            let digits: String = hex.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
            let Some(semi) = hex.as_bytes().get(digits.len()).copied() else {
                break;
            };
            if semi != b';' || digits.is_empty() {
                break;
            }
            let code = u32::from_str_radix(&digits, 16).ok();
            (2 + 1 + digits.len() + 1, code.and_then(char::from_u32))
        } else {
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            let Some(semi) = rest.as_bytes().get(digits.len()).copied() else {
                break;
            };
            if semi != b';' || digits.is_empty() {
                break;
            }
            let code = digits.parse::<u32>().ok();
            (2 + digits.len() + 1, code.and_then(char::from_u32))
        };
        let Some(ch) = ch else { break };
        out.replace_range(start..start + end_rel, &ch.to_string());
    }
    out
}

/// Format like MediaWiki `#expr` display: integers without `.0`, else trim zeros.
fn format_mw_number(v: f64) -> String {
    if !v.is_finite() {
        return String::new();
    }
    if (v - v.round()).abs() < 1e-9 {
        return format!("{}", v.round() as i64);
    }
    let s = format!("{v:.10}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Tiny `+ - * / ( )` evaluator for `#expr` and `davg` bonus=`1+7`.
fn eval_simple_expr(input: &str) -> Option<f64> {
    let s: String = input
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if s.is_empty() {
        return Some(0.0);
    }
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0usize;
    let v = parse_expr_sum(&chars, &mut i)?;
    if i != chars.len() {
        return None;
    }
    Some(v)
}

fn parse_expr_sum(chars: &[char], i: &mut usize) -> Option<f64> {
    let mut v = parse_expr_prod(chars, i)?;
    while *i < chars.len() {
        match chars[*i] {
            '+' => {
                *i += 1;
                v += parse_expr_prod(chars, i)?;
            }
            '-' => {
                *i += 1;
                v -= parse_expr_prod(chars, i)?;
            }
            _ => break,
        }
    }
    Some(v)
}

fn parse_expr_prod(chars: &[char], i: &mut usize) -> Option<f64> {
    let mut v = parse_expr_unary(chars, i)?;
    while *i < chars.len() {
        match chars[*i] {
            '*' => {
                *i += 1;
                v *= parse_expr_unary(chars, i)?;
            }
            '/' => {
                *i += 1;
                let d = parse_expr_unary(chars, i)?;
                if d == 0.0 {
                    return None;
                }
                v /= d;
            }
            _ => break,
        }
    }
    Some(v)
}

fn parse_expr_unary(chars: &[char], i: &mut usize) -> Option<f64> {
    if *i < chars.len() && chars[*i] == '+' {
        *i += 1;
        return parse_expr_unary(chars, i);
    }
    if *i < chars.len() && chars[*i] == '-' {
        *i += 1;
        return Some(-parse_expr_unary(chars, i)?);
    }
    parse_expr_atom(chars, i)
}

fn parse_expr_atom(chars: &[char], i: &mut usize) -> Option<f64> {
    if *i < chars.len() && chars[*i] == '(' {
        *i += 1;
        let v = parse_expr_sum(chars, i)?;
        if *i >= chars.len() || chars[*i] != ')' {
            return None;
        }
        *i += 1;
        return Some(v);
    }
    let start = *i;
    while *i < chars.len() && (chars[*i].is_ascii_digit() || chars[*i] == '.') {
        *i += 1;
    }
    if start == *i {
        return None;
    }
    chars[start..*i].iter().collect::<String>().parse().ok()
}

/// `start` is the byte index just after the opening `{{`.
///
/// `{{{params}}}` must not affect `{{`/`}}` depth — otherwise `#if:{{{1|}}}`
/// closes early and the rest of e.g. Template:of spills as space-indented Pre.
/// Only treat `}}}` as a param close while a `{{{` is open; otherwise
/// `{{lcfirst:x}}}}` (close nested + close outer) would be eaten as one triple.
fn find_balanced_str(text: &str, start: usize) -> Option<(usize, &str)> {
    let bytes = text.as_bytes();
    let mut depth = 1i32;
    let mut depth_triple = 0i32;
    let mut i = start;
    while i + 1 < bytes.len() {
        if i + 2 < bytes.len() && bytes[i] == b'{' && bytes[i + 1] == b'{' && bytes[i + 2] == b'{'
        {
            depth_triple += 1;
            i += 3;
            continue;
        }
        if i + 2 < bytes.len()
            && bytes[i] == b'}'
            && bytes[i + 1] == b'}'
            && bytes[i + 2] == b'}'
            && depth_triple > 0
        {
            depth_triple -= 1;
            i += 3;
            continue;
        }
        if depth_triple > 0 {
            i += 1;
            continue;
        }
        if bytes[i] == b'{' && bytes[i + 1] == b'{' {
            depth += 1;
            i += 2;
            continue;
        }
        if bytes[i] == b'}' && bytes[i + 1] == b'}' {
            depth -= 1;
            if depth == 0 {
                return Some((i + 2, &text[start..i]));
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    None
}

fn split_template(inner: &str) -> (String, HashMap<String, String>) {
    let parts = split_pipe_top(inner);
    let name = parts.first().cloned().unwrap_or_default();
    let mut params = HashMap::new();
    let mut anon = 0u32;
    for part in parts.into_iter().skip(1) {
        if let Some((k, v)) = split_named_param(&part) {
            params.insert(k, v);
        } else {
            anon += 1;
            // Keep surrounding spaces — `{{rn1|10|6| to }}` needs them in sep.
            params.insert(anon.to_string(), part);
        }
    }
    (name.trim().to_string(), params)
}

/// Split `name=value` only on an `=` that is outside nested `{{…}}` / `[[…]]`.
///
/// Without this, `{{message|text|…{{refsrc|…|nethack=5.0.0}}}}` steals the
/// explanation into a bogus named param because of the nested `=`.
fn split_named_param(part: &str) -> Option<(String, String)> {
    let bytes = part.as_bytes();
    let mut depth_brace = 0i32;
    let mut depth_bracket = 0i32;
    let mut depth_triple = 0i32;
    let mut i = 0usize;
    while i < bytes.len() {
        if i + 2 < bytes.len() && bytes[i] == b'{' && bytes[i + 1] == b'{' && bytes[i + 2] == b'{'
        {
            depth_triple += 1;
            i += 3;
            continue;
        }
        if i + 2 < bytes.len()
            && bytes[i] == b'}'
            && bytes[i + 1] == b'}'
            && bytes[i + 2] == b'}'
            && depth_triple > 0
        {
            depth_triple -= 1;
            i += 3;
            continue;
        }
        if depth_triple > 0 {
            i += 1;
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'{' && bytes[i + 1] == b'{' {
            depth_brace += 1;
            i += 2;
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'}' && bytes[i + 1] == b'}' {
            depth_brace -= 1;
            i += 2;
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'[' && bytes[i + 1] == b'[' {
            depth_bracket += 1;
            i += 2;
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b']' && bytes[i + 1] == b']' {
            depth_bracket -= 1;
            i += 2;
            continue;
        }
        if bytes[i] == b'=' && depth_brace == 0 && depth_bracket == 0 {
            let key = part[..i].trim();
            // Named params may include spaces (`resistances conveyed`). Prose
            // with an equals sign (`chance is 1/2 = 50%`) stays positional.
            if !is_template_param_name(key) {
                return None;
            }
            return Some((key.to_string(), part[i + 1..].trim().to_string()));
        }
        i += 1;
    }
    None
}

/// MediaWiki-style template parameter name: letters/digits/`_`/`-`, with
/// optional spaces (e.g. `resistances conveyed`). Rejects empty keys and
/// sentence-like fragments that appear in positional args with `=`.
fn is_template_param_name(key: &str) -> bool {
    if key.is_empty() || key.len() > 64 {
        return false;
    }
    let mut has_letter = false;
    let mut spaces = 0u32;
    for c in key.chars() {
        match c {
            'a'..='z' | 'A'..='Z' => has_letter = true,
            '0'..='9' | '_' | '-' => {}
            ' ' => {
                spaces += 1;
                if spaces > 5 {
                    return false;
                }
            }
            _ => return false,
        }
    }
    has_letter
}

fn split_pipe_top(s: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut depth_brace = 0i32;
    let mut depth_bracket = 0i32;
    let mut depth_triple = 0i32;
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        // {{{params}}} are opaque to pipe-splitting and {{ }} depth.
        if c == '{' && i + 2 < chars.len() && chars[i + 1] == '{' && chars[i + 2] == '{' {
            depth_triple += 1;
            cur.push_str("{{{");
            i += 3;
            continue;
        }
        if c == '}'
            && i + 2 < chars.len()
            && chars[i + 1] == '}'
            && chars[i + 2] == '}'
            && depth_triple > 0
        {
            depth_triple -= 1;
            cur.push_str("}}}");
            i += 3;
            continue;
        }
        if depth_triple > 0 {
            cur.push(c);
            i += 1;
            continue;
        }
        if c == '{' && i + 1 < chars.len() && chars[i + 1] == '{' {
            depth_brace += 1;
            cur.push_str("{{");
            i += 2;
            continue;
        }
        if c == '}' && i + 1 < chars.len() && chars[i + 1] == '}' {
            depth_brace -= 1;
            cur.push_str("}}");
            i += 2;
            continue;
        }
        if c == '[' && i + 1 < chars.len() && chars[i + 1] == '[' {
            depth_bracket += 1;
            cur.push_str("[[");
            i += 2;
            continue;
        }
        if c == ']' && i + 1 < chars.len() && chars[i + 1] == ']' {
            depth_bracket -= 1;
            cur.push_str("]]");
            i += 2;
            continue;
        }
        if c == '|' && depth_brace == 0 && depth_bracket == 0 {
            parts.push(std::mem::take(&mut cur));
            i += 1;
            continue;
        }
        cur.push(c);
        i += 1;
    }
    parts.push(cur);
    parts
}

/// Build preformatted lines, expanding `[[target|label]]` to the display label
/// so ASCII diagrams (e.g. Mazes of Menace) keep column alignment.
fn pre_lines_from_text(text: &str) -> Vec<Vec<Span>> {
    if text.is_empty() {
        return Vec::new();
    }
    text.lines().map(parse_pre_line).collect()
}

fn parse_pre_line(line: &str) -> Vec<Span> {
    // Sokoban solutions put '''A''' bold labels beside ASCII maps.
    parse_inline(line)
}

fn parse_ttymap_pre(inner: &str) -> Vec<Vec<MapGlyph>> {
    let inner = inner.trim_matches('\n');
    if inner.is_empty() {
        return Vec::new();
    }
    inner.lines().map(parse_ttymap_line).collect()
}

fn parse_ttymap_line(line: &str) -> Vec<MapGlyph> {
    let mut out = Vec::new();
    let span_re = re(
        &TTYMAP_SPAN_RE,
        r#"(?is)<span\s+c="([^"]*)">(.*?)</span>"#,
    );
    let mut last = 0usize;
    for caps in span_re.captures_iter(line) {
        let whole = caps.get(0).expect("match");
        if whole.start() > last {
            push_ttymap_chars(&mut out, &line[last..whole.start()], None);
        }
        let color = Some(caps[1].to_string());
        push_ttymap_chars(&mut out, &decode_basic_entities(&caps[2]), color);
        last = whole.end();
    }
    if last < line.len() {
        push_ttymap_chars(&mut out, &line[last..], None);
    }
    out
}

fn push_ttymap_chars(out: &mut Vec<MapGlyph>, text: &str, color: Option<String>) {
    for ch in text.chars() {
        out.push(MapGlyph {
            ch,
            color: color.clone(),
        });
    }
}

fn parse_blocks(text: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();

        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // Space/tab-indented lines are MediaWiki pre (Sokoban solutions, …),
        // even when they begin with `----` after trim — don't treat as `<hr>`.
        if !(line.starts_with(' ') || line.starts_with('\t'))
            && (trimmed == "----" || trimmed.starts_with("----"))
        {
            blocks.push(Block::Rule);
            i += 1;
            continue;
        }

        // Pre / map: lines starting with space, or <pre>...</pre>
        if trimmed.starts_with("<pre") || trimmed.starts_with("<PRE") {
            let mut buf = String::new();
            let mut j = i;
            loop {
                if j >= lines.len() {
                    break;
                }
                buf.push_str(lines[j]);
                buf.push('\n');
                if lines[j].to_ascii_lowercase().contains("</pre>") {
                    j += 1;
                    break;
                }
                j += 1;
            }
            let is_ttymap = buf.to_ascii_lowercase().contains("ttymap");
            let inner = re(&PRE_RE, r"(?is)<pre[^>]*>(.*?)</pre>")
                .captures(&buf)
                .map(|c| c[1].to_string())
                .unwrap_or_else(|| strip_html(&buf));
            if is_ttymap {
                blocks.push(Block::TtyMap {
                    rows: parse_ttymap_pre(&inner),
                });
            } else {
                blocks.push(Block::Pre {
                    lines: pre_lines_from_text(inner.trim_end_matches('\n')),
                });
            }
            i = j;
            continue;
        }

        if line.starts_with(' ') || line.starts_with('\t') {
            let mut pre_lines: Vec<Vec<Span>> = Vec::new();
            while i < lines.len()
                && (lines[i].starts_with(' ')
                    || lines[i].starts_with('\t')
                    || lines[i].is_empty())
            {
                if lines[i].is_empty() {
                    // blank inside pre block — keep if next is still indented
                    if i + 1 < lines.len()
                        && (lines[i + 1].starts_with(' ') || lines[i + 1].starts_with('\t'))
                    {
                        pre_lines.push(Vec::new());
                        i += 1;
                        continue;
                    }
                    break;
                }
                // One leading space is MediaWiki pre markup, not content.
                let content = lines[i]
                    .strip_prefix(' ')
                    .or_else(|| lines[i].strip_prefix('\t'))
                    .unwrap_or(lines[i]);
                pre_lines.push(parse_pre_line(content));
                i += 1;
            }
            blocks.push(Block::Pre { lines: pre_lines });
            continue;
        }

        // Table — MediaWiki allows DL-indent before the opener (`:{|` on Pet).
        if table_open_line(trimmed).is_some() {
            let (table, next) = parse_table(&lines, i);
            blocks.push(table);
            i = next;
            continue;
        }

        // Callout fence from upcoming/recent/encyclopedia templates.
        if let Some(rest) = trimmed.strip_prefix("<<<nw:") {
            let rest = rest.trim().trim_end_matches('>').trim_end_matches(':').trim();
            let (label, version) = match rest.split_once('|') {
                Some((l, v)) => (
                    l.trim(),
                    v.trim().trim_end_matches('>').trim(),
                ),
                None => (rest, ""),
            };
            i += 1;
            let mut body = String::new();
            while i < lines.len() {
                if lines[i].trim() == ">>>" {
                    i += 1;
                    break;
                }
                if !body.is_empty() {
                    body.push('\n');
                }
                body.push_str(lines[i].trim_end());
                i += 1;
            }
            let title = if version.is_empty() {
                Vec::new()
            } else if label == "encyclopedia" {
                // Attribution is plain text, not a wiki link.
                vec![Span::Text(version.to_string())]
            } else {
                vec![Span::Link {
                    text: vec![Span::Text(version.to_string())],
                    target: LinkTarget::Wiki {
                        title: normalize_title(version),
                        section: None,
                    },
                }]
            };
            blocks.push(Block::Callout {
                label: label.to_string(),
                title,
                body: parse_inline(body.trim()),
            });
            continue;
        }

        // Heading: == Title ==
        if let Some((level, title)) = parse_heading(trimmed) {
            blocks.push(Block::Heading {
                level,
                spans: parse_inline(title),
            });
            i += 1;
            continue;
        }

        // Lists — blank lines between items stay in the same list (Ascension kit
        // Gloves uses blank lines; Helmet does not — keep spacing consistent).
        if trimmed.starts_with('*') || trimmed.starts_with('#') {
            let ordered = trimmed.starts_with('#');
            let mut items = Vec::new();
            while i < lines.len() {
                let t = lines[i].trim();
                if t.is_empty() {
                    // Peek: more list items ahead → skip blank; else end list.
                    let more = lines[i + 1..]
                        .iter()
                        .map(|l| l.trim())
                        .find(|l| !l.is_empty())
                        .is_some_and(|l| {
                            let marker = if ordered { '#' } else { '*' };
                            l.starts_with(marker)
                        });
                    if more {
                        i += 1;
                        continue;
                    }
                    break;
                }
                let marker = if ordered { '#' } else { '*' };
                if !t.starts_with(marker) {
                    break;
                }
                let content = t.trim_start_matches(marker).trim_start_matches([marker, ' ']);
                items.push(parse_inline(content));
                i += 1;
            }
            blocks.push(Block::List { ordered, items });
            continue;
        }

        // Definition list (;term / :definition) — Template:message and similar.
        if trimmed.starts_with(';') {
            let mut items = Vec::new();
            while i < lines.len() {
                let t = lines[i].trim();
                if !t.starts_with(';') {
                    break;
                }
                let term = t.trim_start_matches(';').trim();
                i += 1;
                let mut defs = Vec::new();
                while i < lines.len() {
                    let d = lines[i].trim();
                    if !d.starts_with(':') {
                        break;
                    }
                    defs.push(d.trim_start_matches(':').trim().to_string());
                    i += 1;
                }
                let def = defs.join(" ");
                items.push((parse_inline(term), parse_inline(&def)));
            }
            blocks.push(Block::DefList { items });
            continue;
        }

        // Paragraph: gather until blank / next block.
        // Important: if we break immediately (e.g. a lone "=" line that is not a
        // valid heading), we must still advance `i` or this loop never ends.
        let start = i;
        let mut para = String::new();
        while i < lines.len() {
            let t = lines[i].trim();
            if t.is_empty()
                || t.starts_with('=')
                || table_open_line(t).is_some()
                || t.starts_with('|')
                || t.starts_with('!')
                || t.starts_with('*')
                || t.starts_with('#')
                || t.starts_with(';')
                || t.starts_with(':')
                || t.starts_with("----")
                || t.starts_with("<<<nw:")
                || t == ">>>"
                || lines[i].starts_with(' ')
                || t.starts_with("<pre")
            {
                break;
            }
            if !para.is_empty() {
                para.push(' ');
            }
            para.push_str(t);
            i += 1;
        }
        if !para.is_empty() {
            blocks.push(Block::Paragraph {
                spans: parse_inline(&para),
            });
        } else {
            // Unrecognized/special line — emit as plain text and move on.
            blocks.push(Block::Paragraph {
                spans: parse_inline(trimmed),
            });
            i = start + 1;
        }
    }
    blocks
}

/// `{|` or `:{|` / `::{|` (indent colons before a table opener).
fn table_open_line(trimmed: &str) -> Option<&str> {
    let rest = trimmed.trim_start_matches(':').trim_start();
    if rest.starts_with("{|") {
        Some(rest)
    } else {
        None
    }
}

fn parse_table(lines: &[&str], start: usize) -> (Block, usize) {
    let mut rows: Vec<TableRow> = Vec::new();
    let mut current = TableRow {
        cells: Vec::new(),
        is_header: false,
    };
    // `<pre class="ttymap">` (and plain `<pre>`) inside a cell must keep its
    // newlines. Otherwise continuation joins map rows with spaces (Themed room).
    let mut in_pre = false;
    let mut i = start + 1;
    while i < lines.len() {
        let raw_line = lines[i];
        let trimmed = raw_line.trim();
        if in_pre {
            if let Some(cell) = current.cells.last_mut() {
                append_table_cell_line(cell, raw_line, true);
            }
            if line_closes_pre(raw_line) {
                in_pre = false;
            }
            i += 1;
            continue;
        }
        // Space/tab-indented lines are MediaWiki pre *inside* the cell (Sokoban
        // next-level nowiki maps). Must run before `|` cell detection — after
        // trim those lines look like `|..........|` and would split the row.
        if raw_line.starts_with(' ') || raw_line.starts_with('\t') {
            if let Some(cell) = current.cells.last_mut() {
                let content = raw_line
                    .strip_prefix(' ')
                    .or_else(|| raw_line.strip_prefix('\t'))
                    .unwrap_or(raw_line);
                append_table_cell_line(cell, content, true);
            }
            i += 1;
            continue;
        }
        if trimmed.starts_with("|}") {
            if !current.cells.is_empty() {
                rows.push(current);
            }
            return (Block::Table { rows }, i + 1);
        }
        if trimmed.starts_with("|-") {
            if !current.cells.is_empty() && !table_row_is_blank(&current) {
                rows.push(std::mem::take(&mut current));
            }
            current = TableRow::default();
            i += 1;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("!") {
            current.is_header = true;
            push_cells(&mut current, rest, true);
            in_pre = rest_opens_unclosed_pre(rest);
            i += 1;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('|') {
            if rest.starts_with('+') {
                // caption — skip
                i += 1;
                continue;
            }
            push_cells(&mut current, rest, false);
            in_pre = rest_opens_unclosed_pre(rest);
            i += 1;
            continue;
        }
        // Start of a pre/map that began on a following line after `|` / `<div>`.
        if trimmed.to_ascii_lowercase().starts_with("<pre") {
            if let Some(cell) = current.cells.last_mut() {
                append_table_cell_line(cell, raw_line, true);
            }
            in_pre = !line_closes_pre(raw_line);
            i += 1;
            continue;
        }
        // continuation of previous cell (skill-table bullets, wrapped prose, …)
        if let Some(cell) = current.cells.last_mut() {
            // In-cell headings (Alignment two-column layout): ====Title==== → bold.
            // Cells only hold spans, so we can't nest Block::Heading.
            if let Some((_level, title)) = parse_heading(trimmed) {
                if !spans_are_blank(&cell.spans) {
                    cell.spans.push(Span::Text("\n".into()));
                }
                cell.spans
                    .push(Span::Bold(vec![Span::Text(title.to_string())]));
                i += 1;
                continue;
            }
            // `:` is wiki indent / DL markup used like `*` in recipe tables (Alchemy).
            let is_list = trimmed.starts_with('*')
                || trimmed.starts_with('#')
                || trimmed.starts_with(':');
            let line = if let Some(rest) = trimmed.strip_prefix('*') {
                format!("•{rest}")
            } else if let Some(rest) = trimmed.strip_prefix(':') {
                format!("•{rest}")
            } else {
                trimmed.to_string()
            };
            let cell_empty = spans_are_blank(&cell.spans);
            if !cell_empty {
                // List items get their own line inside the cell (Weapons / Combat / Spells).
                // Non-list continuations after a heading/list also prefer a newline when
                // the previous span ended with a structural break — keep list behavior.
                cell.spans
                    .push(Span::Text(if is_list { "\n".into() } else { " ".into() }));
            }
            cell.spans.extend(parse_inline(&line));
        }
        i += 1;
    }
    if !current.cells.is_empty() && !table_row_is_blank(&current) {
        rows.push(current);
    }
    // Drop trailing blank rows (stray `|-` before `|}`).
    while rows
        .last()
        .is_some_and(table_row_is_blank)
    {
        rows.pop();
    }
    (Block::Table { rows }, i)
}

fn rest_opens_unclosed_pre(rest: &str) -> bool {
    // Only the last `||` / `!!` segment can still be open across following lines.
    let last = rest
        .split("||")
        .flat_map(|p| p.split("!!"))
        .last()
        .unwrap_or(rest);
    let lc = last.to_ascii_lowercase();
    lc.matches("<pre").count() > lc.matches("</pre>").count()
}

fn line_closes_pre(line: &str) -> bool {
    line.to_ascii_lowercase().contains("</pre>")
}

fn append_table_cell_line(cell: &mut TableCell, line: &str, preserve_leading_ws: bool) {
    let content = if preserve_leading_ws {
        line.trim_end_matches('\r')
    } else {
        line.trim()
    };
    if !spans_are_blank(&cell.spans) {
        cell.spans.push(Span::Text("\n".into()));
    }
    cell.spans.extend(parse_inline(content));
}

fn table_row_is_blank(row: &TableRow) -> bool {
    row.cells.is_empty() || row.cells.iter().all(|c| spans_are_blank(&c.spans))
}

fn push_cells(row: &mut TableRow, rest: &str, header: bool) {
    if header {
        row.is_header = true;
    }
    for cell in rest.split("||").flat_map(|p| p.split("!!")) {
        let cell = cell.trim();
        let stripped = cell_content_without_attrs(cell);
        let content = stripped.trim();
        // Leading `:` is DL-indent used as a bullet in recipe tables.
        let content = content
            .strip_prefix(':')
            .map(|r| format!("•{r}"))
            .unwrap_or_else(|| content.to_string());
        row.cells.push(TableCell {
            spans: parse_inline(&content),
            colspan: 1,
        });
    }
}

fn spans_are_blank(spans: &[Span]) -> bool {
    spans.is_empty()
        || spans.iter().all(|s| match s {
            Span::Text(t) | Span::Code(t) => t.chars().all(|c| c.is_whitespace()),
            Span::Bold(i) | Span::Italic(i) | Span::Colored { inner: i, .. } => {
                spans_are_blank(i)
            }
            Span::Link { text, .. } => spans_are_blank(text),
        })
}

/// Strip MediaWiki cell attributes (`style="…"|content`), but never treat the
/// `|` inside `[[target|label]]` / `{{tpl|…}}` as an attribute separator.
///
/// Naive `split_once('|')` + `contains('=')` breaks `{{msl|…}}` after flatten:
/// `[[watchman|<span c="lightgray">@</span>]]` has both `|` and `=`, so the
/// cell was truncated to `<span…>@</span>]]` and leaked raw `]]`.
fn cell_content_without_attrs(cell: &str) -> String {
    let parts = split_pipe_top(cell);
    if parts.len() < 2 {
        return cell.to_string();
    }
    let before = parts[0].trim();
    if before.is_empty() || !before.contains('=') {
        return cell.to_string();
    }
    parts[1..].join("|")
}

fn looks_like_external_url(s: &str) -> bool {
    let s = s.trim();
    let lower = s.to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("//")
}

pub fn parse_inline(text: &str) -> Vec<Span> {
    let has_color_span = text.contains("<span c=\"") || text.contains("<span c='");
    let has_wikilink = text.contains("[[");

    // Color spans inside `[[target|label]]` must not be split out first —
    // that tears the link apart (`[[watchman|` / `@` / ` watchman]]`).
    // Prefer wiki-link boundaries, then color-span-split the gaps and labels.
    if has_color_span && has_wikilink {
        return parse_inline_preserving_links(text);
    }
    if has_color_span {
        return parse_inline_color_spans(text);
    }
    parse_inline_core(&strip_html(text))
}

/// Split on `<span c="…">` markers emitted by color templates.
fn parse_inline_color_spans(text: &str) -> Vec<Span> {
    let span_re = re(
        &TTYMAP_SPAN_RE,
        r#"(?is)<span\s+c="([^"]*)">(.*?)</span>"#,
    );
    let mut spans = Vec::new();
    let mut last = 0usize;
    for caps in span_re.captures_iter(text) {
        let whole = caps.get(0).expect("match");
        if whole.start() > last {
            spans.extend(parse_inline_core(&strip_html(&text[last..whole.start()])));
        }
        let color = caps[1].to_string();
        let inner = parse_inline_core(&strip_html(&decode_basic_entities(&caps[2])));
        spans.push(Span::Colored { color, inner });
        last = whole.end();
    }
    if last < text.len() {
        spans.extend(parse_inline_core(&strip_html(&text[last..])));
    }
    spans
}

/// Walk text so `[[…]]` stays intact even when the label holds color spans.
fn parse_inline_preserving_links(text: &str) -> Vec<Span> {
    let chars: Vec<char> = text.chars().collect();
    let mut spans = Vec::new();
    let mut i = 0usize;
    let mut buf = String::new();

    while i < chars.len() {
        if chars[i] == '[' && i + 1 < chars.len() && chars[i + 1] == '[' {
            if let Some((end, inner)) = find_wiki_link(&chars, i + 2) {
                if !buf.is_empty() {
                    spans.extend(parse_inline_color_spans(&std::mem::take(&mut buf)));
                }
                spans.push(parse_wiki_link(&inner));
                i = end;
                continue;
            }
            if i + 2 < chars.len() && chars[i + 2] == ']' {
                buf.push('[');
                i += 3;
                continue;
            }
        }
        buf.push(chars[i]);
        i += 1;
    }
    if !buf.is_empty() {
        spans.extend(parse_inline_color_spans(&buf));
    }
    spans
}

fn parse_inline_core(text: &str) -> Vec<Span> {
    let mut spans = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    let mut buf = String::new();

    let flush = |buf: &mut String, spans: &mut Vec<Span>| {
        if !buf.is_empty() {
            spans.push(Span::Text(std::mem::take(buf)));
        }
    };

    while i < chars.len() {
        // External [url label] — only when the first token looks like a URL,
        // so literals like [left |right |] from nowiki are left alone.
        // Closing `]` must ignore `]` inside nested `[[wiki links]]` (e.g.
        // `[https://… different [[font]]s]` on Graphical user interface).
        if chars[i] == '[' && i + 1 < chars.len() && chars[i + 1] != '[' {
            if let Some(close) = find_external_link_close(&chars, i + 1) {
                let inner: String = chars[i + 1..close].iter().collect();
                let (url, label) = match inner.split_once(|c: char| c.is_whitespace()) {
                    Some((u, l)) => (u, Some(l.trim())),
                    None => (inner.as_str(), None),
                };
                if looks_like_external_url(url) {
                    flush(&mut buf, &mut spans);
                    let label_spans = match label {
                        Some(l) if !l.is_empty() => parse_inline(l),
                        _ => vec![Span::Text(url.to_string())],
                    };
                    spans.push(Span::Link {
                        text: label_spans,
                        target: LinkTarget::External {
                            url: url.to_string(),
                        },
                    });
                    i = close + 1;
                    continue;
                }
            }
        }

        // Wiki [[link]] / [[link|label]]
        if chars[i] == '[' && i + 1 < chars.len() && chars[i + 1] == '[' {
            if let Some((end, inner)) = find_wiki_link(&chars, i + 2) {
                flush(&mut buf, &mut spans);
                spans.push(parse_wiki_link(&inner));
                i = end;
                continue;
            }
            // MediaWiki: `[[]` displays a literal `[` (inventory / command key).
            if i + 2 < chars.len() && chars[i + 2] == ']' {
                flush(&mut buf, &mut spans);
                spans.push(Span::Text("[".into()));
                i += 3;
                continue;
            }
        }

        // Bold/italic apostrophes
        if chars[i] == '\'' {
            let count = chars[i..].iter().take_while(|&&c| c == '\'').count();
            if count >= 2 {
                flush(&mut buf, &mut spans);
                let marker = count.min(5);
                if let Some((end, inner)) = find_closing_quotes(&chars, i + marker, marker) {
                    let inner_spans = parse_inline(&inner);
                    match marker {
                        5 => spans.push(Span::Bold(vec![Span::Italic(inner_spans)])),
                        3 => spans.push(Span::Bold(inner_spans)),
                        2 => spans.push(Span::Italic(inner_spans)),
                        _ => spans.push(Span::Text(inner)),
                    }
                    i = end;
                    continue;
                }
            }
        }

        buf.push(chars[i]);
        i += 1;
    }
    flush(&mut buf, &mut spans);
    spans
}

/// Index of the closing `]` for an external `[url label]`, skipping `[[…]]`.
fn find_external_link_close(chars: &[char], start: usize) -> Option<usize> {
    let mut i = start;
    let mut wiki_depth = 0i32;
    while i < chars.len() {
        if wiki_depth == 0 && chars[i] == ']' {
            return Some(i);
        }
        if chars[i] == '\n' && wiki_depth == 0 {
            return None;
        }
        if i + 1 < chars.len() && chars[i] == '[' && chars[i + 1] == '[' {
            wiki_depth += 1;
            i += 2;
            continue;
        }
        if wiki_depth > 0
            && i + 1 < chars.len()
            && chars[i] == ']'
            && chars[i + 1] == ']'
        {
            wiki_depth -= 1;
            i += 2;
            continue;
        }
        i += 1;
    }
    None
}

fn find_wiki_link(chars: &[char], start: usize) -> Option<(usize, String)> {
    let mut depth = 1i32;
    let mut i = start;
    while i < chars.len() {
        if i + 1 < chars.len() && chars[i] == '[' && chars[i + 1] == '[' {
            depth += 1;
            i += 2;
            continue;
        }
        if i + 1 < chars.len() && chars[i] == ']' && chars[i + 1] == ']' {
            depth -= 1;
            if depth == 0 {
                let inner: String = chars[start..i].iter().collect();
                return Some((i + 2, inner));
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    None
}

fn find_closing_quotes(chars: &[char], start: usize, marker: usize) -> Option<(usize, String)> {
    let mut i = start;
    while i + marker <= chars.len() {
        if chars[i..i + marker].iter().all(|&c| c == '\'') {
            // Prefer longest match at end; ensure we don't over-consume if more quotes
            let inner: String = chars[start..i].iter().collect();
            return Some((i + marker, inner));
        }
        i += 1;
    }
    None
}

fn parse_wiki_link(inner: &str) -> Span {
    let (target_part, label_part) = match inner.split_once('|') {
        Some((t, l)) => (t.trim(), l.trim()),
        None => (inner.trim(), inner.trim()),
    };
    let (title, section) = match target_part.split_once('#') {
        Some((t, s)) => (normalize_title(t), Some(s.to_string())),
        None => (normalize_title(target_part), None),
    };
    // Pipe trick: [[Title (disambig)|]] → Title
    let label_text = if inner.contains('|') && label_part.is_empty() {
        title
            .split_once(" (")
            .map(|(a, _)| a.to_string())
            .unwrap_or(title.clone())
    } else if label_part.is_empty() {
        title.clone()
    } else {
        label_part.to_string()
    };

    // Labels may contain color spans from {{msl}} / {{monsymlink}} / legend RHS.
    let label_spans = if label_part.is_empty() && inner.contains('|') {
        vec![Span::Text(label_text)]
    } else if label_text.contains("<span c=\"") || label_text.contains("<span c='") {
        parse_inline(&label_text)
    } else if label_part.is_empty() {
        vec![Span::Text(label_text)]
    } else {
        // Keep bold/italic inside ordinary labels.
        parse_inline_core(&strip_html(&label_text))
    };

    if title.to_ascii_lowercase().starts_with("http://")
        || title.to_ascii_lowercase().starts_with("https://")
    {
        return Span::Link {
            text: label_spans,
            target: LinkTarget::External { url: title },
        };
    }

    Span::Link {
        text: label_spans,
        target: LinkTarget::Wiki { title, section },
    }
}

fn strip_html(text: &str) -> String {
    let mut s = re(&BR_RE, r"(?is)<br\s*/?>")
        .replace_all(text, "\n")
        .into_owned();
    // Soften common TeX inside <math> before stripping tags.
    s = re(&MATH_RE, r"(?is)<math\b[^>]*>(.*?)</math>")
        .replace_all(&s, |caps: &regex::Captures| simplify_tex(&caps[1]))
        .into_owned();
    s = strip_html_tags(&s);
    html_entities(&s)
}

/// Remove real HTML/wiki tags without eating NetHack message placeholders
/// such as `<An object/Objects>`, `<has/have>`, or Pet-table `<random>` / `<none>`.
fn strip_html_tags(text: &str) -> String {
    // Tag name + optional proper attributes (name or name="value"), or a bare
    // self-closing name. Rejects `<an object/objects>` because `/objects` is
    // not a valid attribute or `/>` terminator.
    re(
        &ANY_TAG_RE,
        r#"(?is)</?([a-zA-Z][a-zA-Z0-9]*)(?:\s+[a-zA-Z_:][\w:.-]*(?:\s*=\s*(?:"[^"]*"|'[^']*'|[^\s"'=<>`]+))?)*\s*/?>"#,
    )
    .replace_all(text, |caps: &regex::Captures| {
        let name = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        if is_strippable_html_tag(name) {
            String::new()
        } else {
            // Keep unknown bare tags as literal text (wiki uses <random>, <none>, …).
            caps.get(0).map(|m| m.as_str().to_string()).unwrap_or_default()
        }
    })
    .into_owned()
}

fn is_strippable_html_tag(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "a" | "b" | "i" | "u" | "s" | "em" | "strong" | "span" | "div" | "p"
            | "br" | "hr" | "tt" | "code" | "pre" | "small" | "big" | "sub" | "sup"
            | "ul" | "ol" | "li" | "dl" | "dt" | "dd" | "table" | "tr" | "td" | "th"
            | "thead" | "tbody" | "tfoot" | "caption" | "font" | "center" | "blockquote"
            | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "img" | "nowiki" | "includeonly"
            | "noinclude" | "onlyinclude" | "ref" | "references" | "gallery" | "math"
            | "poem" | "syntaxhighlight" | "source" | "kbd" | "var" | "abbr"
            | "cite" | "q" | "mark" | "wbr" | "ruby" | "rt" | "rp"
            | "section" | "simpletabs" | "tab" | "imagemap"
    )
}

fn simplify_tex(tex: &str) -> String {
    let mut s = tex.to_string();
    s = re(&FRAC_TEX_RE, r"\\frac\{([^{}]+)\}\{([^{}]+)\}")
        .replace_all(&s, "($1)/($2)")
        .into_owned();
    s = s.replace("\\times", "×").replace("\\cdot", "·");
    s
}

fn html_entities(s: &str) -> String {
    decode_basic_entities(s)
        .replace("&#39;", "'")
        .replace("&mdash;", "—")
        .replace("&ndash;", "–")
        .replace("&frasl;", "/")
}

fn parse_heading(line: &str) -> Option<(u8, &str)> {
    let bytes = line.as_bytes();
    if !line.starts_with('=') {
        return None;
    }
    let mut level = 0usize;
    while level < bytes.len() && bytes[level] == b'=' && level < 6 {
        level += 1;
    }
    if level == 0 || !line.ends_with('=') {
        return None;
    }
    let mut end = bytes.len();
    let mut trailing = 0usize;
    while end > level && bytes[end - 1] == b'=' && trailing < level {
        end -= 1;
        trailing += 1;
    }
    if trailing != level || end < level {
        return None;
    }
    let title = line[level..end].trim();
    if title.is_empty() {
        return None;
    }
    Some((level as u8, title))
}

pub fn normalize_title(title: &str) -> String {
    let t = title.replace('_', " ");
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    t.trim().to_string()
}

pub fn collect_template_names(raw: &str) -> Vec<String> {
    let mut names = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'{' && bytes[i + 1] == b'{' {
            if i + 2 < bytes.len() && bytes[i + 2] == b'{' {
                if let Some(end) = find_triple_close(bytes, i + 3) {
                    i = end + 3;
                    continue;
                }
            }
            if let Some((end, inner)) = find_balanced_str(raw, i + 2) {
                let name = inner.split('|').next().unwrap_or("").trim();
                let name = name.trim_start_matches(':').trim();
                if is_plausible_template_name(name) {
                    names.push(normalize_title(name));
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
    names
}

fn is_plausible_template_name(name: &str) -> bool {
    if name.is_empty() || name.starts_with('#') {
        return false;
    }
    if name.contains('}') || name.contains('[') || name.contains(']') || name.contains('<') {
        return false;
    }
    let upper = name.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "PAGENAME"
            | "PAGENAMEE"
            | "SUBPAGENAME"
            | "SUBPAGENAMEE"
            | "FULLPAGENAME"
            | "NAMESPACENUMBER"
            | "NS"
            | "SITENAME"
            | "BASEPAGENAME"
    ) {
        return false;
    }
    // Titles are mostly letters/digits with light punctuation.
    let ok = name
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '/' | ':' | '-' | '\'' | '.' | '_'));
    ok && name.chars().any(|c| c.is_alphanumeric())
}

pub fn mentions_lua_module(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    lower.contains("#invoke:")
        || lower.contains("{{#invoke")
        || lower.contains("module:")
        || re(&INVOKE_RE, r"(?i)\{\{\s*#invoke:").is_match(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirect_parse() {
        assert_eq!(
            parse_redirect("#REDIRECT [[Bag of holding]]"),
            Some("Bag of holding".into())
        );
    }

    #[test]
    fn guidebook_does_not_recurse_docs() {
        let mut templates = HashMap::new();
        templates.insert(
            "guidebook".into(),
            r#"<includeonly><div class="nhguidebook">{{#tag:poem|{{{1}}}}}</div></includeonly><noinclude>
Docs: {{guidebook|should not expand recursively}}
</noinclude>"#
                .into(),
        );
        let doc = render_fast(
            "Intro {{guidebook|Elves are agile and quick.}}\nOutro",
            &templates,
            Some("Wizard"),
        );
        let plain = doc.plain_text();
        assert!(plain.contains("Elves are agile"), "{plain}");
        assert!(!plain.contains("should not expand recursively"), "{plain}");
        assert!(!plain.contains("This template is for formatting"), "{plain}");
        assert!(
            plain.matches("Elves are agile").count() == 1,
            "guidebook must not recurse: {plain}"
        );
    }

    #[test]
    fn role_skill_table_template_expands() {
        let mut templates = HashMap::new();
        templates.insert(
            "wizard skill table".into(),
            r#"{| class="prettytable"
! colspan="2" | Wizard skills
|-
! Max !! Skills
|-
| Basic
|
* ''Weapons:'' [[short sword]]
* ''Combat:'' [[bare hands]]
|-
| Expert
|
* ''Weapons:'' [[dagger]]
* ''Spells:'' [[attack spells|attack]]
|}"#
            .into(),
        );
        let doc = render_fast(
            "==Skills==\nWizards have skills:\n{{Wizard skill table}}\nDone.\n",
            &templates,
            Some("Wizard"),
        );
        let plain = doc.plain_text();
        assert!(
            doc.blocks.iter().any(|b| matches!(b, Block::Table { .. })),
            "expected skill table: {plain}\n{:?}",
            doc.blocks
        );
        assert!(plain.contains("Wizard skills"), "{plain}");
        assert!(plain.contains("Basic") && plain.contains("Expert"), "{plain}");
        assert!(plain.contains("dagger") && plain.contains("attack"), "{plain}");
        // Categories must be separate lines within the Skills cell, not one run-on.
        let Block::Table { rows } = doc
            .blocks
            .iter()
            .find(|b| matches!(b, Block::Table { .. }))
            .unwrap()
        else {
            unreachable!();
        };
        fn span_text(spans: &[Span]) -> String {
            let mut out = String::new();
            for sp in spans {
                match sp {
                    Span::Text(t) | Span::Code(t) => out.push_str(t),
                    Span::Bold(i) | Span::Italic(i) | Span::Colored { inner: i, .. } => {
                        out.push_str(&span_text(i));
                    }
                    Span::Link { text, .. } => out.push_str(&span_text(text)),
                }
            }
            out
        }
        let basic = rows
            .iter()
            .find(|r| {
                r.cells
                    .first()
                    .is_some_and(|c| span_text(&c.spans).contains("Basic"))
            })
            .expect("Basic row");
        let flat = span_text(&basic.cells[1].spans);
        assert!(
            flat.contains('\n') && flat.split('\n').count() >= 2,
            "Weapons/Combat should be on separate lines: {flat:?}"
        );
    }

    #[test]
    fn of_template_does_not_leak_preformatted() {
        // Regression: {{{params}}} inside #if confused find_balanced, spilling
        // indented leftovers that became Block::Pre mid-sentence.
        let mut templates = HashMap::new();
        templates.insert(
            "of".into(),
            r#"<includeonly>[[{{{1}}} of {{#switch:{{{2}}}|ESP|Yendor={{{2}}}|{{lcfirst:{{{2}}}}}}}|{{{2}}}]]{{
#if:{{{6|}}}
 |, [[{{{1}}} of {{{3}}}|{{{3}}}]], [[{{{1}}} of {{{4}}}|{{{4}}}]], [[{{{1}}} of {{{5}}}|{{{5}}}]], {{#if:{{{or|}}}|or|{{#if:{{{and|}}}|and}}}} [[{{{1}}} of {{{6}}}|{{{6}}}]]
 |{{#if:{{{5|}}}
   |, [[{{{1}}} of {{{3}}}|{{{3}}}]], [[{{{1}}} of {{{4}}}|{{{4}}}]], {{#if:{{{or|}}}|or|{{#if:{{{and|}}}|and}}}} [[{{{1}}} of {{{5}}}|{{{5}}}]]
   |{{#if:{{{4|}}}
     |, [[{{{1}}} of {{{3}}}|{{{3}}}]], {{#if:{{{or|}}}|or|{{#if:{{{and|}}}|and}}}} [[{{{1}}} of {{{4}}}|{{{4}}}]]
     |{{#if:{{{3|}}}
       |{{#if:{{{or|}}}|&#32;or|{{#if:{{{and|}}}|&#32;and|,}}}} [[{{{1}}} of {{{3}}}|{{{3}}}]]
      }}
    }}
  }}
}}</includeonly>"#
                .into(),
        );
        templates.insert(
            "spell of".into(),
            "#REDIRECT [[Template:Spellbook of]]".into(),
        );
        templates.insert(
            "spellbook of".into(),
            "<includeonly>{{of|spellbook|{{{1}}}|{{{2|}}}|{{{3|}}}|{{{4|}}}|and={{{and|}}}|or={{{or|}}}|{{{5|}}}}}</includeonly>"
                .into(),
        );
        templates.insert(
            "! of".into(),
            "#REDIRECT [[Template:Potion of]]".into(),
        );
        templates.insert(
            "potion of".into(),
            "<includeonly>{{of|potion|{{{1}}}|{{{2|}}}|{{{3|}}}|{{{4|}}}|and={{{and|}}}|or={{{or|}}}|{{{5|}}}}}</includeonly>"
                .into(),
        );
        let doc = render_fast(
            "using the {{spell of|healing}} spell then {{! of|full healing}} if possible. End.",
            &templates,
            None,
        );
        assert!(
            !doc.blocks.iter().any(|b| matches!(b, Block::Pre { .. })),
            "of/#if must not spill into Pre: {:?}",
            doc.blocks
        );
        let plain = doc.plain_text();
        assert!(plain.contains("healing spell"), "{plain}");
        assert!(plain.contains("full healing if possible"), "{plain}");
        assert!(!plain.contains('\n') || plain.lines().count() <= 2, "{plain}");
    }

    #[test]
    fn table_colon_lines_become_bullets() {
        let empty = HashMap::new();
        let doc = render_fast(
            "{|\n| \n: booze + enlightenment\n| confusion\n|}",
            &empty,
            None,
        );
        let plain = doc.plain_text();
        assert!(plain.contains('•'), "expected bullet not colon: {plain}");
        assert!(!plain.contains(": booze"), "{plain}");
    }

    #[test]
    fn html_entities_le_ge_minus() {
        let empty = HashMap::new();
        let doc = render_fast(
            "{|\n| &le; &minus;10 || &ge; 10\n|}",
            &empty,
            None,
        );
        let plain = doc.plain_text();
        assert!(plain.contains('≤'), "{plain}");
        assert!(plain.contains('≥'), "{plain}");
        assert!(plain.contains('−'), "{plain}");
        assert!(!plain.contains("&le;"), "{plain}");
        assert!(!plain.contains("&minus;"), "{plain}");
    }

    #[test]
    fn list_blank_lines_stay_one_list() {
        let empty = HashMap::new();
        let doc = render_fast(
            "* one\n\n* two\n* three\n",
            &empty,
            None,
        );
        let lists: Vec<_> = doc
            .blocks
            .iter()
            .filter(|b| matches!(b, Block::List { .. }))
            .collect();
        assert_eq!(lists.len(), 1, "expected one list, got: {:?}", doc.blocks);
        let Block::List { items, .. } = lists[0] else {
            unreachable!();
        };
        assert_eq!(items.len(), 3, "{items:?}");
    }

    #[test]
    fn version_badges_are_suppressed() {
        let empty = HashMap::new();
        let doc = render_fast(
            "Hello {{nethack-367}} {{variant-343}} world",
            &empty,
            None,
        );
        let plain = doc.plain_text();
        assert!(plain.contains("Hello") && plain.contains("world"), "{plain}");
        assert!(!plain.contains("nethack-367"), "{plain}");
        assert!(!plain.contains('['), "{plain}");
    }

    #[test]
    fn spellbook_infobox_includes_wiki_fields() {
        let empty = HashMap::new();
        let doc = render_fast(
            "{{spellbook|name=magic missile|level=2|type=attack|turns=4|direction=[[ray]]|equiv=[[wand of magic missile]]|abundance=4.5%|role=wizard}}\n",
            &empty,
            Some("Spellbook of magic missile"),
        );
        let plain = doc.plain_text();
        assert!(plain.contains("Appearance") || plain.contains("random"), "{plain}");
        assert!(plain.contains("Abundance") && plain.contains("4.5%"), "{plain}");
        assert!(plain.contains("Ink to write") && plain.contains("10–19"), "{plain}");
        assert!(plain.contains("Power cost") && plain.contains("10"), "{plain}");
        assert!(plain.contains("Equivalent") && plain.contains("wand of magic missile"), "{plain}");
        assert!(plain.contains("Special for") && plain.contains("wizard"), "{plain}");
        assert!(plain.contains("Direction") && plain.contains("ray"), "{plain}");
    }

    #[test]
    fn item_infobox_renders_gem() {
        let empty = HashMap::new();
        let doc = render_fast(
            "{{item|color=magenta|symbol=*|name=amethyst stone|appearance=violet gem|cost=600|weight=1}}\n",
            &empty,
            Some("Amethyst stone"),
        );
        let plain = doc.plain_text();
        assert!(
            doc.blocks.iter().any(|b| matches!(b, Block::Table { .. })),
            "expected item infobox: {plain}"
        );
        assert!(plain.contains("600"), "{plain}");
        assert!(plain.contains("violet gem") || plain.contains("Appearance"), "{plain}");
    }

    #[test]
    fn amulet_and_comestible_infoboxes_render() {
        let empty = HashMap::new();
        let doc = render_fast(
            "{{amulet|name=amulet of ESP|cost=150}}\n\n{{comestible|name=food ration|nutrition=800|turns=5|weight=20|conduct=vegan|cost=45}}\n",
            &empty,
            Some("Amulet of ESP"),
        );
        let plain = doc.plain_text();
        assert!(
            doc.blocks.iter().any(|b| matches!(b, Block::Table { .. })),
            "expected infobox table: {plain}"
        );
        assert!(plain.contains("Base price") || plain.contains("150"), "{plain}");
        assert!(plain.contains("Nutrition") || plain.contains("800"), "{plain}");
    }

    #[test]
    fn of_link_templates_expand_not_arg1() {
        let mut templates = HashMap::new();
        templates.insert(
            "of".into(),
            r#"<includeonly>[[{{{1}}} of {{#switch:{{{2}}}|ESP|Yendor={{{2}}}|{{lcfirst:{{{2}}}}}}}|{{{2}}}]]{{
#if:{{{6|}}}
 |, [[{{{1}}} of {{{3}}}|{{{3}}}]], [[{{{1}}} of {{{4}}}|{{{4}}}]], [[{{{1}}} of {{{5}}}|{{{5}}}]], {{#if:{{{or|}}}|or|{{#if:{{{and|}}}|and}}}} [[{{{1}}} of {{{6}}}|{{{6}}}]]
 |{{#if:{{{5|}}}
   |, [[{{{1}}} of {{{3}}}|{{{3}}}]], [[{{{1}}} of {{{4}}}|{{{4}}}]], {{#if:{{{or|}}}|or|{{#if:{{{and|}}}|and}}}} [[{{{1}}} of {{{5}}}|{{{5}}}]]
   |{{#if:{{{4|}}}
     |, [[{{{1}}} of {{{3}}}|{{{3}}}]], {{#if:{{{or|}}}|or|{{#if:{{{and|}}}|and}}}} [[{{{1}}} of {{{4}}}|{{{4}}}]]
     |{{#if:{{{3|}}}
       |{{#if:{{{or|}}}|&#32;or|{{#if:{{{and|}}}|&#32;and|,}}}} [[{{{1}}} of {{{3}}}|{{{3}}}]]
      }}
    }}
  }}
}}</includeonly>"#
                .into(),
        );
        templates.insert(
            "wand of".into(),
            "<includeonly>{{of|wand|{{{1}}}|{{{2|}}}|{{{3|}}}|{{{4|}}}|and={{{and|}}}|or={{{or|}}}|{{{5|}}}}}</includeonly>"
                .into(),
        );
        templates.insert(
            "ring of".into(),
            "<includeonly>{{of|ring|{{{1}}}|{{{2|}}}|{{{3|}}}|{{{4|}}}|and={{{and|}}}|or={{{or|}}}|{{{5|}}}}}</includeonly>"
                .into(),
        );
        templates.insert(
            "spell of".into(),
            "#REDIRECT [[Template:Spellbook of]]".into(),
        );
        templates.insert(
            "spellbook of".into(),
            "<includeonly>{{of|spellbook|{{{1}}}|{{{2|}}}|{{{3|}}}|{{{4|}}}|and={{{and|}}}|or={{{or|}}}|{{{5|}}}}}</includeonly>"
                .into(),
        );

        let doc = render_fast(
            "{{wand of|fire}} and {{ring of|conflict|slow digestion}} plus {{of|scroll|identify}} and {{spell of|fireball}}",
            &templates,
            None,
        );
        let plain = doc.plain_text();
        // Must be link labels / titles, not bare arg1 collapse.
        assert!(plain.contains("fire"), "{plain}");
        assert!(plain.contains("conflict"), "{plain}");
        assert!(plain.contains("slow digestion"), "{plain}");
        assert!(plain.contains("identify"), "{plain}");
        assert!(plain.contains("fireball"), "{plain}");
        // Full page titles should appear as link targets in structure.
        let text = format!("{doc:?}");
        assert!(
            text.contains("wand of fire") || plain.contains("wand of fire"),
            "expected wand of fire link, got: {plain}\n{text}"
        );
        assert!(
            text.contains("ring of conflict") || plain.contains("ring of conflict"),
            "expected ring of conflict link: {plain}"
        );
        assert!(
            text.contains("scroll of identify") || plain.contains("scroll of identify"),
            "expected scroll of identify link: {plain}"
        );
        assert!(
            text.contains("spellbook of fireball") || plain.contains("spellbook of fireball"),
            "expected spellbook of fireball link: {plain}"
        );
    }

    #[test]
    fn alignment_sa_va_expand() {
        let mut templates = HashMap::new();
        templates.insert(
            "alignment".into(),
            r#"{{#switch: {{lc:{{{1}}}}}
 |l
 |law
 |lawful=[[Image:Lawful.png|20px]]Lawful
 |n
 |neu
 |neutral=[[Image:Neutral.png|20px]]Neutral
 |c
 |cha
 |chaotic=[[Image:Chaotic.png|20px]]Chaotic
 |Unknown alignment
}}"#
            .into(),
        );
        templates.insert(
            "sa".into(),
            r#"<includeonly>[[#{{{1}}}|{{#if:{{{sectionsign|}}}|§&nbsp;}}{{{2|{{{1}}}}}}]]</includeonly>"#
                .into(),
        );
        templates.insert(
            "va".into(),
            r#"<includeonly><span id="{{{1}}}">{{{2|{{{1}}}}}}</span></includeonly>"#.into(),
        );

        let doc = render_fast(
            "Align {{alignment|lawful}} then {{sa|foo}} and {{va|bar}}.",
            &templates,
            None,
        );
        let plain = doc.plain_text();
        assert!(plain.contains("Lawful"), "{plain}");
        assert!(!plain.contains("Image:"), "{plain}");
        assert!(plain.contains("foo"), "{plain}");
        assert!(plain.contains("bar"), "{plain}");
        let has_sa_link = doc.blocks.iter().any(|b| match b {
            Block::Paragraph { spans } => spans.iter().any(|s| {
                matches!(
                    s,
                    Span::Link {
                        target: LinkTarget::Wiki {
                            section: Some(sec),
                            ..
                        },
                        ..
                    } if sec == "foo"
                )
            }),
            _ => false,
        });
        assert!(has_sa_link, "sa should produce an anchor link: {doc:?}");
    }

    #[test]
    fn controlled_expand_breaks_template_cycles() {
        let mut templates = HashMap::new();
        templates.insert("ping".into(), "start {{pong}} end".into());
        templates.insert("pong".into(), "mid {{ping}} mid".into());
        let doc = render_fast("{{ping}}", &templates, None);
        let plain = doc.plain_text();
        assert!(plain.contains("start") && plain.contains("mid"), "{plain}");
        // Must terminate — no unbounded ping/pong repetition.
        assert!(plain.matches("start").count() <= 2, "cycle blew up: {plain}");
    }

    #[test]
    fn religion_side_box_suppressed() {
        let mut templates = HashMap::new();
        templates.insert(
            "religion".into(),
            r#"<div class="thumb tright hoverlist">
{| class="prettytable" style="margin: 0;"
!style="text-align:center;"|'''''[[Religion]] in NetHack'''''
|-
|
* [[aligned priest]]s
* [[alignment]]
|}
</div>"#
            .into(),
        );
        templates.insert(
            "community".into(),
            r#"<div class="thumb tright">
{| class="prettytable"
| ''NetHackWiki''
* [[NetHackWiki:About|About]]
|}
</div>"#
            .into(),
        );
        let doc = render_fast(
            "Intro {{religion}} mid {{community}} outro",
            &templates,
            None,
        );
        let plain = doc.plain_text();
        assert!(plain.contains("Intro") && plain.contains("outro"), "{plain}");
        assert!(
            !plain.contains("aligned priest") && !plain.contains("About"),
            "side/nav boxes must stay suppressed: {plain}"
        );
    }

    #[test]
    fn bugstatus_uses_foreground_colors() {
        let empty = HashMap::new();
        let doc = render_fast(
            "{| \n| {{bugstatus|Open}} || {{bugstatus|fixed}} || {{bugstatus|Fixed}} || {{bugstatus|Help}} || {{bugstatus|Not a bug}} || {{bugstatus|Superseded}}\n|}",
            &empty,
            None,
        );
        let Block::Table { rows } = &doc.blocks[0] else {
            panic!("expected table: {:?}", doc.blocks);
        };
        let cells = &rows[0].cells;
        assert_eq!(cells.len(), 6, "{cells:?}");
        let colors: Vec<Option<&str>> = cells
            .iter()
            .map(|c| match c.spans.first() {
                Some(Span::Colored { color, .. }) => Some(color.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            colors,
            vec![
                Some("red"),
                Some("brightgreen"),
                Some("cyan"),
                Some("yellow"),
                Some("brightblue"),
                Some("lightgray"),
            ],
            "{:?}",
            cells
        );
        let plain = doc.plain_text();
        assert!(plain.contains("Open") && plain.contains("fixed") && plain.contains("Fixed"));
        assert!(plain.contains("Help") && plain.contains("Not a bug"));
    }

    #[test]
    fn davg_and_rn1_compute_damage_math() {
        let empty = HashMap::new();
        // Template:davg examples + Weapon table cells.
        let doc = render_fast(
            "A {{davg|1|4|hover=false}} \
             B {{davg|1|12|bonus=1}} \
             C {{davg|1|12|bonus=1+7}} \
             D {{davg|1|8|2|6|1|8|bonus=7}} \
             E {{davg|1|8|1|4}} \
             R {{rn1|10|6}} \
             S {{rn1|200|800| to }} \
             X {{#expr: (1 * 12 + 1)/2 }}",
            &empty,
            None,
        );
        let plain = doc.plain_text();
        assert!(plain.contains("A 2.5"), "1d4 avg: {plain}");
        assert!(plain.contains("B 7.5"), "1d12+1: {plain}");
        assert!(plain.contains("C 14.5"), "1d12+1+7: {plain}");
        assert!(plain.contains("D 23"), "multi-die+bonus: {plain}");
        assert!(plain.contains("E 7"), "1d8+1d4 avg: {plain}");
        assert!(plain.contains("R 6–15"), "rn1 default sep: {plain}");
        assert!(plain.contains("S 800 to 999"), "rn1 custom sep: {plain}");
        assert!(plain.contains("X 6.5"), "#expr: {plain}");
    }

    #[test]
    fn wiki_link_and_bold() {
        let empty = HashMap::new();
        let doc = render_fast("Hello '''world''' and [[Foo|bar]].", &empty, None);
        assert!(!doc.blocks.is_empty());
        let plain = doc.plain_text();
        assert!(plain.contains("world"));
        assert!(plain.contains("bar"));
    }

    #[test]
    fn pre_map_preserved() {
        let empty = HashMap::new();
        let raw = "Intro\n ######\n #....#\n ######\n";
        let doc = render_fast(raw, &empty, None);
        let has_pre = doc.blocks.iter().any(|b| matches!(b, Block::Pre { .. }));
        assert!(has_pre, "{doc:?}");
    }

    #[test]
    fn pre_ascii_map_expands_links_for_alignment() {
        // Mazes of Menace style: display labels must replace [[target|label]]
        // or columns after the link drift.
        let empty = HashMap::new();
        let raw = "\
 |-5   |[[Astral Plane|Astral]]
 | 1 --/                               \\
 | 2 \\                                 |--[[Dungeons of Doom]]
";
        let doc = render_fast(raw, &empty, Some("Mazes of Menace"));
        let plain = doc.plain_text();
        assert!(plain.contains("Astral"), "{plain}");
        assert!(!plain.contains("[[Astral Plane|Astral]]"), "{plain}");
        assert!(plain.contains("Dungeons of Doom"), "{plain}");
        assert!(!plain.contains("[[Dungeons of Doom]]"), "{plain}");
        // Link display width: "Astral" is 6 chars; raw wikitext is much longer.
        let line1 = plain.lines().next().unwrap_or("");
        assert!(
            line1.contains("|Astral") && !line1.contains("Astral Plane"),
            "{line1}"
        );
        let has_link = doc.blocks.iter().any(|b| match b {
            Block::Pre { lines } => lines.iter().any(|line| {
                line.iter()
                    .any(|s| matches!(s, Span::Link { .. }))
            }),
            _ => false,
        });
        assert!(has_link, "expected clickable links in pre map: {:?}", doc.blocks);
    }

    #[test]
    fn table_basic() {
        let empty = HashMap::new();
        let raw = "{|\n| a || b\n|-\n| c || d\n|}\n";
        let doc = render_fast(raw, &empty, None);
        assert!(doc.blocks.iter().any(|b| matches!(b, Block::Table { .. })));
    }

    #[test]
    fn lone_equals_does_not_hang() {
        let empty = HashMap::new();
        // Regression: "=" lines that aren't headings used to infinite-loop.
        let doc = render_fast("before\n=\nafter\n====\nmore", &empty, None);
        let plain = doc.plain_text();
        assert!(plain.contains("before"));
        assert!(plain.contains("after"));
        assert!(plain.contains("more"));
    }

    #[test]
    fn collect_template_names_ignores_junk() {
        let names = collect_template_names(
            "See {{monsym|dingo}} and {{#ifeq:a|b|yes}} and {{yellow|d}} {{PAGENAME}}",
        );
        assert!(names.iter().any(|n| n.eq_ignore_ascii_case("monsym")));
        assert!(names.iter().any(|n| n.eq_ignore_ascii_case("yellow")));
        assert!(!names.iter().any(|n| n.contains('}')));
        assert!(!names.iter().any(|n| n.eq_ignore_ascii_case("PAGENAME")));
        assert!(!names.iter().any(|n| n.starts_with('#')));
    }

    #[test]
    fn color_and_monsym_render() {
        let mut templates = HashMap::new();
        templates.insert("monsym/dingo".into(), "{{yellow|d}}".into());
        templates.insert("yellow".into(), "<span>{{{1}}}</span>".into());
        let doc = render_fast("A {{monsym|dingo}} and {{red|X}}.", &templates, None);
        let plain = doc.plain_text();
        assert!(plain.contains('d'), "{plain}");
        assert!(plain.contains('X'), "{plain}");
    }

    #[test]
    fn external_link_label_may_contain_wikilinks() {
        let empty = HashMap::new();
        let raw = "[https://www.alt.org/nethack/hterm/ a terminal with [[font]]s (Hack)].";
        let doc = render_fast(raw, &empty, None);
        let plain = doc.plain_text();
        assert!(
            !plain.contains("[[") && !plain.contains("]]"),
            "{plain}"
        );
        assert!(plain.contains("font"), "{plain}");
        assert!(plain.contains("Hack"), "{plain}");
        let has_ext = doc.blocks.iter().any(|b| match b {
            Block::Paragraph { spans } => spans.iter().any(|s| {
                matches!(s, Span::Link { target: LinkTarget::External { .. }, .. })
            }),
            _ => false,
        });
        assert!(has_ext, "{doc:?}");
    }

    #[test]
    fn file_image_strip_keeps_nested_caption_links_balanced() {
        // Naive `[^\]]*` strip left ". Running on Windows XP.]]" orphans.
        let empty = HashMap::new();
        let raw = r#"[[Image:Win32.png|thumb|Hero in [[Minetown]]. Running on Windows XP.]]

After the screenshot."#;
        let doc = render_fast(raw, &empty, Some("GUI"));
        let plain = doc.plain_text();
        assert!(
            !plain.contains("]]") && !plain.contains("[["),
            "File/Image must strip cleanly: {plain}"
        );
        assert!(plain.contains("After the screenshot"), "{plain}");
        assert!(!plain.contains("Minetown"), "image gone, nested caption not leaked: {plain}");
    }

    #[test]
    fn wikilink_newlines_collapse_before_parse() {
        let empty = HashMap::new();
        let raw = "the [[Wikipedia:Seven of Swords|seven\nof swords]].";
        let doc = render_fast(raw, &empty, None);
        let plain = doc.plain_text();
        assert!(
            !plain.contains("]]") && !plain.contains("[["),
            "{plain}"
        );
        assert!(plain.contains("seven"), "{plain}");
        assert!(plain.contains("swords"), "{plain}");
    }

    #[test]
    fn double_bracket_close_renders_as_literal_bracket() {
        // NetHackWiki documents the `[` command as `[[]`.
        let empty = HashMap::new();
        let doc = render_fast("Press [[] to see armor.", &empty, None);
        let plain = doc.plain_text();
        assert!(plain.contains("Press [ to see armor."), "{plain}");
        assert!(!plain.contains("[["), "{plain}");
    }

    #[test]
    fn mcsl_links_to_named_monster_class_page() {
        // Template:Mcsl|G → [[gnome (monster class)|{{white|G}}]], not G (monster class).
        let empty = HashMap::new();
        let doc = render_fast("See {{mcsl|G}} and {{mcsl|D}}.", &empty, None);
        let plain = doc.plain_text();
        assert!(plain.contains('G') && plain.contains('D'), "{plain}");
        let titles: Vec<String> = doc
            .blocks
            .iter()
            .filter_map(|b| match b {
                Block::Paragraph { spans } => Some(spans),
                _ => None,
            })
            .flat_map(|spans| spans.iter())
            .filter_map(|s| match s {
                Span::Link {
                    target: LinkTarget::Wiki { title, .. },
                    ..
                } => Some(title.clone()),
                _ => None,
            })
            .collect();
        assert!(
            titles
                .iter()
                .any(|t| t.eq_ignore_ascii_case("Gnome (monster class)")),
            "expected Gnome (monster class), got {titles:?}"
        );
        assert!(
            titles.iter().any(|t| t.eq_ignore_ascii_case("Dragon")),
            "D links to Dragon (no disambiguator): {titles:?}"
        );
        assert!(
            !titles
                .iter()
                .any(|t| t.eq_ignore_ascii_case("G (monster class)")),
            "must not invent letter-based titles: {titles:?}"
        );
        assert!(
            !plain.contains("{{white"),
            "color templates must be expanded before emit: {plain}"
        );
        let has_white_g = doc.blocks.iter().any(|b| match b {
            Block::Paragraph { spans } => spans.iter().any(|s| match s {
                Span::Link { text, .. } => text.iter().any(|t| {
                    matches!(t, Span::Colored { color, .. } if color == "white")
                }),
                _ => false,
            }),
            _ => false,
        });
        assert!(has_white_g, "expected white colored G in link label: {doc:?}");
    }

    #[test]
    fn msl_colored_glyph_stays_inside_wikilink() {
        // Minetown Monster Placement: {{msl|watchman}} must not leak `]]` /
        // raw `[[target|` after color-span splitting tears the link apart.
        let mut templates = HashMap::new();
        templates.insert("monsym/watchman".into(), "{{lightgray|@}}".into());
        templates.insert("monsym/watch captain".into(), "{{green|@}}".into());
        templates.insert("monsym/aligned cleric".into(), "{{white|@}}".into());
        let raw = r#"{| class="wikitable"
! Monster !! Symbol !! Location
|-
| The Watch || {{msl|watchman}} x 4<br>{{msl|watch captain}} || Patrolling
|-
| Cleric || {{msl|aligned cleric}} || In temple
|}"#;
        let doc = render_fast(raw, &templates, Some("Minetown"));
        let plain = doc.plain_text();
        assert!(
            !plain.contains("]]") && !plain.contains("[["),
            "wikilink brackets must not leak: {plain}"
        );
        assert!(plain.contains('@'), "{plain}");
        assert!(!plain.contains("watchman]]"), "{plain}");

        let has_linked_color = doc.blocks.iter().any(|b| match b {
            Block::Table { rows } => rows.iter().any(|row| {
                row.cells.iter().any(|cell| {
                    cell.spans.iter().any(|s| match s {
                        Span::Link { text, target } => {
                            matches!(target, LinkTarget::Wiki { title, .. } if title == "watchman")
                                && text.iter().any(|t| {
                                    matches!(t, Span::Colored { color, .. } if color == "lightgray")
                                })
                        }
                        _ => false,
                    })
                })
            }),
            _ => false,
        });
        assert!(
            has_linked_color,
            "expected Link[Colored@] to watchman: {:?}",
            doc.blocks
        );
    }

    #[test]
    fn dungeon_feature_glyphs_keep_color_and_entities() {
        let empty = HashMap::new();
        let raw = r#"
* {{lightgray|>}} {{lightgray|<}} [[Staircases]]
* {{brown|+}} {{brown|-}} {{brown|&#124;}} [[Door]]s
* {{red|&#125;}} [[Molten lava]]
* {{black|&nbsp;}} [[Air]]
"#;
        let doc = render_fast(raw, &empty, Some("Dungeon feature"));
        let plain = doc.plain_text();
        assert!(plain.contains('>'), "{plain}");
        assert!(plain.contains('|'), "&#124; should become |: {plain}");
        assert!(!plain.contains("&#124;"), "{plain}");
        assert!(plain.contains('}'), "&#125; should become }}: {plain}");
        assert!(!plain.contains("&#125;"), "{plain}");
        // Colored spans present for lava.
        let has_red = doc.blocks.iter().any(|b| match b {
            Block::List { items, .. } => items.iter().any(|item| {
                item.iter().any(|s| matches!(s, Span::Colored { color, .. } if color == "red"))
            }),
            _ => false,
        });
        assert!(has_red, "expected red colored glyph: {:?}", doc.blocks);
    }

    #[test]
    fn suppress_chrome_templates() {
        let empty = HashMap::new();
        let doc = render_fast("Hello {{todo|fix}} {{wikipedia}} world", &empty, None);
        let plain = doc.plain_text();
        assert!(plain.contains("Hello"));
        assert!(plain.contains("world"));
        assert!(!plain.to_ascii_lowercase().contains("todo"));
        assert!(!plain.to_ascii_lowercase().contains("wikipedia"));
    }

    #[test]
    fn monster_box_renders_fields() {
        let empty = HashMap::new();
        let raw = "{{monster|name=killer bee|symbol={{yellow|a}}|difficulty=5|attacks=Sting}}";
        let doc = render_fast(raw, &empty, Some("Killer bee"));
        assert!(
            doc.blocks
                .iter()
                .any(|b| matches!(b, Block::Table { .. })),
            "{:?}",
            doc.blocks
        );
        let plain = doc.plain_text();
        assert!(plain.contains("killer bee"), "{plain}");
        assert!(plain.contains("Difficulty") && plain.contains('5'), "{plain}");
        assert!(plain.contains("Sting"), "{plain}");
    }

    #[test]
    fn monster_box_includes_resistances_conveyed() {
        // Param name has a space; rejecting whitespace keys dropped this row
        // on every monster page (Gelatinous cube, Killer bee, …).
        let empty = HashMap::new();
        let raw = r#"{{monster
 |name=gelatinous cube
 |resistances=[[fire resistance]], [[cold resistance]]
 |resistances conveyed=[[fire resistance]] (10%), [[cold resistance]] (10%)
}}"#;
        let doc = render_fast(raw, &empty, Some("Gelatinous cube"));
        let plain = doc.plain_text();
        assert!(
            plain.contains("Resistances conveyed"),
            "missing conveyed row: {plain}"
        );
        assert!(plain.contains("10%"), "{plain}");
    }

    #[test]
    fn spaced_template_param_names_parse() {
        assert_eq!(
            split_named_param("resistances conveyed=Poison (30%)"),
            Some((
                "resistances conveyed".into(),
                "Poison (30%)".into()
            ))
        );
        // Prose with `=` is not a named param.
        assert_eq!(split_named_param("chance is 1/2 = 50%"), None);
        assert_eq!(
            split_named_param("difficulty=8"),
            Some(("difficulty".into(), "8".into()))
        );
    }







    #[test]
    fn ttyscreen_color_wrapped_replacechars_becomes_ttymap() {
        // Drowning: float ttyscreen + {{lightgray|…}} around replacecharsblock.
        // Without unwrapping, color flatten HTML-escapes the <pre> and the map
        // collapses into a junk paragraph (`|x}} |@D}`). Brace-balanced unwrap
        // also fails because map water tiles are literal `}}`.
        let mut templates = HashMap::new();
        templates.insert("monsym/grid bug".into(), "{{magenta|x}}".into());
        templates.insert("monsym/grid_bug".into(), "{{magenta|x}}".into());
        templates.insert("monsym/red dragon".into(), "{{red|D}}".into());
        templates.insert("monsym/red_dragon".into(), "{{red|D}}".into());
        let raw = r#"Less common forms:

<div style="float:left;" class=ttyscreen>{{lightgray|
<replacecharsblock>
}=[[Water|{{blue|<nowiki>}</nowiki>}}]]
x={{monsym|grid_bug}}
D=[[Red dragon|{{monsym|red_dragon}}]]
@={{white|@}}
newline=<br>

| }}
|x}}
|@D}
|x}}
| }}
</replacecharsblock>
}}</div>
If the dragon {{monsym|red_dragon}} is a pet."#;
        let doc = render_fast(raw, &templates, Some("Drowning"));
        let plain = doc.plain_text();
        assert!(
            !plain.contains("}}=}") && !plain.contains("newline="),
            "legend must not leak: {plain}"
        );
        assert!(
            !plain.contains("}} If the dragon"),
            "stray template braces must not prefix prose: {plain}"
        );
        let maps = doc.blocks.iter().filter(|b| matches!(b, Block::TtyMap { .. })).count();
        assert_eq!(maps, 1, "expected one TtyMap, got {plain}\n{:?}", doc.blocks);
        let Block::TtyMap { rows } = doc
            .blocks
            .iter()
            .find(|b| matches!(b, Block::TtyMap { .. }))
            .unwrap()
        else {
            unreachable!();
        };
        assert!(rows.len() >= 5, "expected ≥5 map rows: {rows:?}");
        let flat: String = rows.iter().flat_map(|r| r.iter().map(|g| g.ch)).collect();
        assert!(flat.contains('}'), "water tiles: {flat}");
        assert!(flat.contains('x'), "grid bugs: {flat}");
        assert!(flat.contains('D'), "dragon: {flat}");
        assert!(flat.contains('@'), "hero: {flat}");
    }

    #[test]
    fn ttymap_mcsl_legend_does_not_leak_into_map() {
        // Minetown Alley Town: first legend entry is {{mcsl|G}}; a parse miss
        // used to flip into map mode and print `G=G` / `%=[[door|+]]` rows.
        let mut templates = HashMap::new();
        templates.insert("monsym/gnomish wizard".into(), "{{brightblue|G}}".into());
        templates.insert("monsym/aligned cleric".into(), "{{white|@}}".into());
        let raw = r#"
<div class="ttymap"><replacecharsblock rules="ttymap">
G={{mcsl|G}}
Ĝ={{msl|gnomish wizard}}
@={{msl|aligned cleric}}
%=[[door|{{red|+}}]]

 -----
 |.G@.|
 |.%..|
 -----
</replacecharsblock></div>
"#;
        let doc = render_fast(raw, &templates, Some("Minetown"));
        let plain = doc.plain_text();
        assert!(
            !plain.contains("G=G") && !plain.contains("%=[["),
            "legend must not appear as map rows: {plain}"
        );
        assert!(plain.contains("|."), "map geometry: {plain}");
        let Some(Block::TtyMap { rows }) = doc
            .blocks
            .iter()
            .find(|b| matches!(b, Block::TtyMap { .. }))
        else {
            panic!("expected TtyMap: {:?}", doc.blocks);
        };
        let flat: String = rows.iter().flat_map(|r| r.iter().map(|g| g.ch)).collect();
        assert!(flat.contains('G'), "{flat}");
        assert!(flat.contains('@'), "{flat}");
        assert!(flat.contains('+'), "door %→+: {flat}");
        assert!(!flat.contains('='), "no legend equals in map: {flat}");
    }

    #[test]
    fn self_closing_ref_does_not_swallow_page() {
        let empty = HashMap::new();
        let raw = r#"==Maps==
===Alley Town===
Food shops.<ref name="alleyfood"/><ref name="monkfood"/> More text.

===College Town===
College content.

==Variants==
===SpliceHack====
Source.<ref>https://example.com/minetn.lua</ref>
"#;
        let doc = render_fast(raw, &empty, Some("Minetown"));
        let plain = doc.plain_text();
        assert!(plain.contains("College Town"), "heading kept: {plain}");
        assert!(plain.contains("College content"), "{plain}");
        assert!(plain.contains("Variants"), "{plain}");
        assert!(plain.contains("Alley Town"), "{plain}");
        assert!(!plain.contains("alleyfood"), "{plain}");
        assert!(!plain.contains("example.com"), "{plain}");
    }

    #[test]
    fn references_section_is_stripped() {
        let empty = HashMap::new();
        let raw = r#"==Description==
Useful text.

==References==
<references/>
{{nethack-367}}

==External links==
Keep this.
"#;
        let doc = render_fast(raw, &empty, Some("Minetown"));
        let plain = doc.plain_text();
        assert!(plain.contains("Useful text"), "{plain}");
        assert!(plain.contains("External links"), "{plain}");
        assert!(plain.contains("Keep this"), "{plain}");
        assert!(
            !plain.contains("References"),
            "References heading should be gone: {plain}"
        );
        assert!(
            !plain.contains("nethack-367"),
            "version badge inside References should be gone: {plain}"
        );
    }

    #[test]
    fn potion_infobox_renders_defaults() {
        let empty = HashMap::new();
        let raw = r#"{{potion
 |name=healing
 |cost=100
 |muse=def
}}
A '''potion of healing''' is a type of potion.
"#;
        let doc = render_fast(raw, &empty, Some("Potion of healing"));
        assert!(
            doc.blocks
                .iter()
                .any(|b| matches!(b, Block::Table { .. })),
            "expected potion infobox: {:?}",
            doc.blocks
        );
        let plain = doc.plain_text();
        assert!(plain.contains("Potion of healing"), "{plain}");
        assert!(plain.contains("Name") && plain.contains("healing"), "{plain}");
        assert!(
            plain.contains("Appearance") && plain.to_ascii_lowercase().contains("random"),
            "{plain}"
        );
        assert!(
            plain.contains("Base price") && plain.contains("100"),
            "{plain}"
        );
        assert!(plain.contains("Weight") && plain.contains("20"), "{plain}");
        assert!(
            plain.contains("Monster use") && plain.to_ascii_lowercase().contains("defensive"),
            "{plain}"
        );
        assert!(plain.contains('!'), "potion glyph: {plain}");
    }

    #[test]
    fn level_infobox_renders_flags() {
        let empty = HashMap::new();
        let raw = r#"{{level|Valley of the Dead|
 |branch=Gehennom
 |from=1|to=1
 |bones=yes
 |teleport=no
 |mapping=no
 |digfloor=no
 |digwalls=no
}}
The '''Valley of the Dead''' is the first level of [[Gehennom]].
"#;
        let doc = render_fast(raw, &empty, Some("Valley of the Dead"));
        let plain = doc.plain_text();
        assert!(
            doc.blocks
                .iter()
                .any(|b| matches!(b, Block::Table { .. })),
            "expected level infobox table: {:?}",
            doc.blocks
        );
        assert!(plain.contains("Location"), "{plain}");
        assert!(plain.contains("Level 1 of"), "{plain}");
        assert!(plain.contains("Gehennom"), "{plain}");
        assert!(plain.contains("Bones") && plain.contains("Yes"), "{plain}");
        assert!(plain.contains("Mappable") && plain.contains("No"), "{plain}");
        assert!(plain.contains("Teleportable"), "{plain}");
        assert!(plain.contains("Diggable floor"), "{plain}");
        assert!(plain.contains("Diggable walls"), "{plain}");
        // Title must not also dump as a stray lead prefix from {{{1}}}.
        assert!(
            !plain.starts_with("Valley of the Dead The Valley"),
            "level name should not prefix lead: {plain}"
        );
    }

    #[test]
    fn artifact_weapon_infobox_renders() {
        let empty = HashMap::new();
        let raw = "{{artifact weapon|name=Excalibur|base=long sword|smalldmg=1d8 +1d10|largedmg=1d12 +1d10|tohit=+1d5|affiliation=<ul><li>[[lawful]]</li><li>[[intelligent]]</li></ul>|whenwielded=<ul><li>[[drain resistance]]</li></ul>|cost=4000|weight=40|material=iron}}";
        let doc = render_fast(raw, &empty, Some("Excalibur"));
        let plain = doc.plain_text();
        assert!(plain.contains("Excalibur"), "{plain}");
        assert!(plain.contains("Base item") && plain.contains("long sword"), "{plain}");
        assert!(plain.contains("Damage vs. small"), "{plain}");
        assert!(plain.contains("lawful") && plain.contains("intelligent"), "{plain}");
        assert!(plain.contains("Base price") && plain.contains("4000"), "{plain}");
        assert!(plain.contains("drain resistance"), "{plain}");
    }

    #[test]
    fn tool_infobox_includes_monster_use() {
        let empty = HashMap::new();
        let raw = "{{tool|name=bag of holding|appearance=bag|cost=100|weight=15|material=cloth|muse=misc}}";
        let doc = render_fast(raw, &empty, Some("Bag of holding"));
        let plain = doc.plain_text();
        assert!(plain.contains("bag of holding"), "{plain}");
        assert!(plain.contains("Appearance") && plain.contains("bag"), "{plain}");
        assert!(plain.contains("Base price") && plain.contains("100"), "{plain}");
        assert!(plain.contains("Monster use") && plain.contains("misc"), "{plain}");
    }

    #[test]
    fn ttymap_applies_legend_and_keeps_line_structure() {
        let empty = HashMap::new();
        let raw = r#"==Map==
<div class="ttymap"><replacecharsblock rules="ttymap">
@=[[you|{{white|@}}]]
R=[[door|{{red|+}}]]
&=[[Riders|{{magenta|&}}]]

                              -----
                              |.R.&|
---------------               |.@.|
|.............|               -----
</replacecharsblock></div>
"#;
        let doc = render_fast(raw, &empty, Some("Astral Plane"));
        assert!(
            doc.blocks
                .iter()
                .any(|b| matches!(b, Block::TtyMap { .. } | Block::Pre { .. })),
            "expected map block: {:?}",
            doc.blocks
        );
        let plain = doc.plain_text();
        // Legend substitutions: R→+, keep @ and &
        assert!(plain.contains('+'), "{plain}");
        assert!(!plain.contains('R'), "legend key R should be replaced: {plain}");
        // Map geometry must not be smashed onto one line.
        let map_lines: Vec<&str> = plain
            .lines()
            .filter(|l| l.contains('|') || l.contains('-'))
            .collect();
        assert!(
            map_lines.len() >= 4,
            "expected multiple map lines, got {}: {plain}",
            map_lines.len()
        );
        // A line that starts with '|' must remain its own row.
        assert!(
            plain.lines().any(|l| l.starts_with('|')),
            "{plain}"
        );
    }

    #[test]
    fn ttymap_rules_map_lava_l_to_brace() {
        // Plane of Fire style: rules="ttymap" supplies L→} (molten lava).
        let empty = HashMap::new();
        let raw = r#"
<div class="ttymap"><replacecharsblock rules="ttymap">
@=[[you|{{white|@}}]]
X={{white|.}}

..........
....LLLL..
....X@X...
..........
</replacecharsblock></div>
"#;
        let doc = render_fast(raw, &empty, Some("Plane of Fire"));
        let plain = doc.plain_text();
        assert!(plain.contains('}'), "lava L should become }}: {plain}");
        assert!(!plain.contains('L'), "raw L keys should be substituted: {plain}");
        assert!(plain.contains('@'), "{plain}");
        assert!(
            plain.lines().any(|l| l.contains("...@...")),
            "X should become . around @: {plain}"
        );
        let Some(Block::TtyMap { rows }) = doc
            .blocks
            .iter()
            .find(|b| matches!(b, Block::TtyMap { .. }))
        else {
            panic!("expected TtyMap: {:?}", doc.blocks);
        };
        let lava = rows
            .iter()
            .flat_map(|r| r.iter())
            .find(|g| g.ch == '}')
            .expect("lava glyph");
        assert_eq!(lava.color.as_deref(), Some("red"), "{lava:?}");
        let you = rows
            .iter()
            .flat_map(|r| r.iter())
            .find(|g| g.ch == '@')
            .expect("@");
        assert_eq!(you.color.as_deref(), Some("white"), "{you:?}");
    }

    #[test]
    fn ttymap_equals_key_not_confused_with_space_key() {
        // Moloch's Sanctum: `=={{purple|-}}` maps '=' → purple '-', and must
        // not be parsed as a space key that expands each rock tile into "=-".
        let empty = HashMap::new();
        let raw = r#"
<div class="ttymap"><replacecharsblock rules="ttymap">
!={{purple|{{!}}}}
=={{purple|-}}
A={{brightblue|-}}
B={{brightblue|{{!}}}}
Temple={{gray|Temple}}

                                       !!!
                --------------         !!!
                |............|         !!! -------
          -------............-----     !!! |.....|
       ----....^^^^^^^^^^^.......------===|......----
       |.......^-AAAAAAA-^.........|......+.........|
     |.........^B.TempleB^.........----!!!|..........|
</replacecharsblock></div>
"#;
        let doc = render_fast(raw, &empty, Some("Moloch's Sanctum"));
        let plain = doc.plain_text();
        assert!(
            !plain.contains("=-="),
            "space must not expand to '=-': {plain}"
        );
        assert!(
            plain.lines().any(|l| l.contains("|||")),
            "! → purple | divider: {plain}"
        );
        assert!(
            plain.lines().any(|l| l.contains("---") && l.contains("|||")),
            "= → purple - next to divider: {plain}"
        );
        assert!(
            plain.contains("Temple"),
            "multi-char Temple label: {plain}"
        );
        let Some(Block::TtyMap { rows }) = doc
            .blocks
            .iter()
            .find(|b| matches!(b, Block::TtyMap { .. }))
        else {
            panic!("expected TtyMap: {:?}", doc.blocks);
        };
        // Leading rock is a single space glyph, not a two-glyph "=-" pair.
        let first = &rows[0];
        assert!(
            first.len() >= 3 && first[0].ch == ' ' && first[1].ch == ' ' && first[2].ch == ' ',
            "expected space rock tiles, got {:?}",
            first.iter().take(8).collect::<Vec<_>>()
        );
        let purple_bar = rows
            .iter()
            .flat_map(|r| r.iter())
            .find(|g| g.ch == '|' && g.color.as_deref() == Some("purple"));
        assert!(purple_bar.is_some(), "purple | from ! missing: {rows:?}");
        let purple_dash = rows
            .iter()
            .flat_map(|r| r.iter())
            .find(|g| g.ch == '-' && g.color.as_deref() == Some("purple"));
        assert!(purple_dash.is_some(), "purple - from = missing: {rows:?}");
        let blue_wall = rows
            .iter()
            .flat_map(|r| r.iter())
            .find(|g| g.ch == '-' && g.color.as_deref() == Some("brightblue"));
        assert!(blue_wall.is_some(), "brightblue - from A missing");
    }

    #[test]
    fn sokoban_next_level_nowiki_maps_stay_in_two_cells() {
        let empty = HashMap::new();
        let raw = r#"{| class="prettytable"
|[[Sokoban Level 2a]]
 <nowiki> ----          -----------</nowiki>
 <nowiki>--.@--------   |.........|</nowiki>
 <nowiki>|..........|   |.........|</nowiki>
 <nowiki>|.0-----0-.|   |.........|</nowiki>
 <nowiki>-----..|..|</nowiki>
 <nowiki>    -------</nowiki>
|[[Sokoban Level 2b]]
 <nowiki>-----------       -----------</nowiki>
 <nowiki>|....|....---     |.........|</nowiki>
 <nowiki>-----------------------------</nowiki>
|}
"#;
        let doc = render_fast(raw, &empty, Some("Sokoban Level 1a"));
        let Some(Block::Table { rows }) = doc.blocks.iter().find(|b| matches!(b, Block::Table { .. }))
        else {
            panic!("expected table: {:?}", doc.blocks);
        };
        assert_eq!(rows.len(), 1, "one row: {rows:?}");
        assert_eq!(
            rows[0].cells.len(),
            2,
            "two side-by-side maps, not split on |: {} cells",
            rows[0].cells.len()
        );
        fn cell_text(c: &crate::document::TableCell) -> String {
            let mut out = String::new();
            fn walk(spans: &[Span], out: &mut String) {
                for sp in spans {
                    match sp {
                        Span::Text(t) | Span::Code(t) => out.push_str(t),
                        Span::Bold(i) | Span::Italic(i) | Span::Colored { inner: i, .. } => {
                            walk(i, out)
                        }
                        Span::Link { text, .. } => walk(text, out),
                    }
                }
            }
            walk(&c.spans, &mut out);
            out
        }
        let a = cell_text(&rows[0].cells[0]);
        let b = cell_text(&rows[0].cells[1]);
        assert!(
            a.contains('\n') && a.lines().any(|l| l.contains("--.@--------")),
            "2a map rows: {a:?}"
        );
        assert!(
            a.lines().any(|l| l.contains("|..........|")),
            "2a pipe rows kept in-cell: {a:?}"
        );
        assert!(
            b.contains('\n') && b.contains("-----------"),
            "2b map: {b:?}"
        );
    }

    #[test]
    fn section_lst_tags_are_stripped() {
        // Spellbook uses Labeled Section Transclusion markers around tables.
        let empty = HashMap::new();
        let raw = r#"Attack

<section begin="attack_spells"/>
{|class="prettytable"
!Spellbook
!Level
|-
|[[Spellbook of force bolt]]
|1
|}
<section end="attack_spells"/>
"#;
        let doc = render_fast(raw, &empty, Some("Spellbook"));
        let plain = doc.plain_text();
        assert!(
            !plain.contains("<section") && !plain.contains("attack_spells"),
            "LST chrome must not appear: {plain}"
        );
        assert!(
            plain.contains("force bolt") && plain.contains("Attack"),
            "{plain}"
        );
    }

    #[test]
    fn in_cell_headings_render_as_bold() {
        // Alignment: two-column layout tables with ====Section==== inside cells.
        let empty = HashMap::new();
        let raw = r#"{| border="0"
|width="50%" valign="top"|
====Lawful advantages====
* You may receive Grayswandir.
|valign="top"|
====Lawful disadvantages====
* The mysterious force is harsher.
|}
"#;
        let doc = render_fast(raw, &empty, Some("Alignment"));
        let plain = doc.plain_text();
        assert!(
            !plain.contains("===="),
            "raw heading markup must not leak: {plain}"
        );
        assert!(
            plain.contains("Lawful advantages") && plain.contains("Lawful disadvantages"),
            "{plain}"
        );
        let Some(Block::Table { rows }) = doc
            .blocks
            .iter()
            .find(|b| matches!(b, Block::Table { .. }))
        else {
            panic!("expected table: {:?}", doc.blocks);
        };
        assert_eq!(rows[0].cells.len(), 2, "{rows:?}");
        fn has_bold_title(spans: &[Span], want: &str) -> bool {
            spans.iter().any(|s| match s {
                Span::Bold(inner) => {
                    let mut t = String::new();
                    for sp in inner {
                        if let Span::Text(x) = sp {
                            t.push_str(x);
                        }
                    }
                    t == want
                }
                _ => false,
            })
        }
        assert!(
            has_bold_title(&rows[0].cells[0].spans, "Lawful advantages"),
            "{:?}",
            rows[0].cells[0].spans
        );
        assert!(
            has_bold_title(&rows[0].cells[1].spans, "Lawful disadvantages"),
            "{:?}",
            rows[0].cells[1].spans
        );
    }

    #[test]
    fn colon_indented_table_parses_as_table() {
        // Pet (and many articles): `:{|class="prettytable"` indents the table.
        let empty = HashMap::new();
        let raw = r#"Listed below:

:{|class="prettytable"
!Role
!Pet
!Default name
|-
|[[Barbarian]]
|<random>
|Idefix (if little dog)
|-
|[[Caveman]]
|[[little dog]]
|Slasher
|-
|[[Wizard]]
|[[kitten]]
|<none>
|}
"#;
        let doc = render_fast(raw, &empty, Some("Pet"));
        let plain = doc.plain_text();
        let Some(Block::Table { rows }) = doc
            .blocks
            .iter()
            .find(|b| matches!(b, Block::Table { .. }))
        else {
            panic!("expected Table, not smashed paragraph: {plain}\n{:?}", doc.blocks);
        };
        assert!(rows.len() >= 4, "header+rows: {rows:?}");
        assert_eq!(rows[0].cells.len(), 3, "3 columns: {:?}", rows[0]);
        assert!(
            !plain.contains(":{|") && !plain.contains("!Role !Pet"),
            "must not leak raw table markup: {plain}"
        );
        assert!(
            plain.contains("Barbarian") && plain.contains("Idefix"),
            "{plain}"
        );
        assert!(
            plain.contains("<random>") || plain.contains("random"),
            "keep <random> placeholder: {plain}"
        );
        assert!(
            plain.contains("<none>") || plain.contains("none"),
            "keep <none> placeholder: {plain}"
        );
    }

    #[test]
    fn template_injected_drawbridge_map_expands_after_flatten() {
        // Drawbridge: {{caption|{{drawbridgeradius}}|…}} — map only appears after
        // template flatten, so a pre-flatten-only ttymap pass misses it.
        let mut templates = HashMap::new();
        templates.insert(
            "drawbridgeradius".into(),
            r#"<div class="ttyscreen">
<replacecharsblock>
newline=<br>
D={{red|#}}
P={{red|#}}
:={{green|C}}
W={{green|C}}
w={{green|{{!}}}}

  |}}}}}}|....
 |.....}|....
 |....:Ww:...
 |....:PD:..{
 |....:Ww:...
 ......}|....
 |}}}}}}|....
</replacecharsblock>
</div>"#
                .into(),
        );
        templates.insert(
            "caption".into(),
            r#"<div class="caption"><div class="captioninner">{{{1}}}<div class="captiontext">{{{2}}}</div></div></div>"#
                .into(),
        );
        let raw = "{{caption|{{drawbridgeradius}}|Danger (red #) at the [[Castle]]}}\n";
        let doc = render_fast(raw, &templates, Some("Drawbridge"));
        let plain = doc.plain_text();
        assert!(
            doc.blocks
                .iter()
                .any(|b| matches!(b, Block::TtyMap { .. })),
            "expected TtyMap from template: {:?}\n{plain}",
            doc.blocks
        );
        assert!(
            !plain.contains("newline=") && !plain.contains("D=#"),
            "legend must not leak: {plain}"
        );
        assert!(
            plain.lines().any(|l| l.contains(":PD:") || l.contains("#")),
            "drawbridge/portcullis row: {plain}"
        );
        assert!(
            plain.contains("Danger") && plain.contains("Castle"),
            "caption kept: {plain}"
        );
        let Some(Block::TtyMap { rows }) = doc
            .blocks
            .iter()
            .find(|b| matches!(b, Block::TtyMap { .. }))
        else {
            panic!("expected TtyMap");
        };
        let flat: Vec<&MapGlyph> = rows.iter().flatten().collect();
        assert!(
            flat.iter().any(|g| g.ch == '#' && g.color.as_deref() == Some("red")),
            "red danger #: {rows:?}"
        );
        assert!(
            flat.iter()
                .any(|g| g.ch == 'C' && g.color.as_deref() == Some("green")),
            "green control C: {rows:?}"
        );
    }

    #[test]
    fn indented_sokoban_solution_stays_pre_not_hr() {
        // Space-indented solution maps begin with `----`; must not become Rule.
        let empty = HashMap::new();
        let raw = r#"Clear the room:

 -------- ------ '''A''' d
 |<|@...---....| '''B''' rrrr
 |^|-.AB....C..| '''H''' dd
 ----   --------
"#;
        let doc = render_fast(raw, &empty, Some("Sokoban Level 1a"));
        let plain = doc.plain_text();
        assert!(
            !doc.blocks.iter().any(|b| matches!(b, Block::Rule)),
            "indented ---- must not be hr: {:?}",
            doc.blocks
        );
        assert!(
            plain.lines().any(|l| l.contains("-------- ------") && l.contains('A')),
            "top solution row with boulder A kept: {plain}"
        );
        assert!(
            plain.lines().any(|l| l.contains("|<|@...---....|")),
            "map body: {plain}"
        );
        let pre_count = doc
            .blocks
            .iter()
            .filter(|b| matches!(b, Block::Pre { .. }))
            .count();
        assert!(pre_count >= 1, "expected Pre block: {:?}", doc.blocks);
    }

    #[test]
    fn ttymap_nhsym_html_legend_colors_glyphs() {
        // Vibrating square uses HTML nhsym spans in the replacechars legend.
        let empty = HashMap::new();
        let raw = r#"
<div class="ttyscreen"><replacecharsblock rules="ttymap">
r=<span class="nhsym clr-orange" title="Too close to the side">.</span>
l=<span class="nhsym clr-brightblue" title="In line with the stairs">.</span>
d=<span class="nhsym clr-yellow" title="Too close to the stairs">.</span>
g=<span class="nhsym clr-green" title="Possible location">X</span>

 -----
 |rldg|
 |g<g|
 -----
</replacecharsblock></div>
"#;
        let doc = render_fast(raw, &empty, Some("Vibrating square"));
        let Some(Block::TtyMap { rows }) = doc
            .blocks
            .iter()
            .find(|b| matches!(b, Block::TtyMap { .. }))
        else {
            panic!("expected TtyMap: {:?}", doc.blocks);
        };
        let plain: String = rows
            .iter()
            .map(|row| row.iter().map(|g| g.ch).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !plain.contains("span") && !plain.contains("nhsym"),
            "HTML must not leak into map: {plain}"
        );
        assert!(
            plain.lines().any(|l| l.contains("|...X|")),
            "rldg keys → colored dots + X: {plain}"
        );
        let mid = rows
            .iter()
            .find(|r| r.len() >= 6 && r.iter().any(|g| g.ch == 'X'))
            .unwrap_or_else(|| panic!("expected X glyph: {plain}"));
        assert!(
            mid.iter().any(|g| g.color.as_deref() == Some("orange")),
            "orange side marker: {mid:?}"
        );
        assert!(
            mid.iter()
                .any(|g| g.ch == 'X' && g.color.as_deref() == Some("green")),
            "green X: {mid:?}"
        );
        assert!(
            mid.iter()
                .any(|g| g.color.as_deref() == Some("brightblue")),
            "brightblue: {mid:?}"
        );
        assert!(
            mid.iter().any(|g| g.color.as_deref() == Some("yellow")),
            "yellow: {mid:?}"
        );
    }

    #[test]
    fn ttymap_inside_table_cell_keeps_newlines() {
        // Themed room: Map column holds `<div class="ttyscreen"><replacecharsblock>`.
        // Must not smash rows into one line or treat map `|.....|` as new cells.
        let empty = HashMap::new();
        let raw = r#"{|class="prettytable"
!Name
!Map
!Notes
|-
|Pillars
|<div class="ttyscreen"><replacecharsblock rules="ttymap">

------------
|..........|
|..........|
|..--..--..|
|..--..--..|
|..........|
|..........|
------------
</replacecharsblock></div>
|Pillars may become lava.
|-
|Circular, small
|
<div class="ttyscreen"><replacecharsblock rules="ttymap">

  ---  
 --.-- 
--...--
|.....|
--...--
 --.-- 
  ---  
</replacecharsblock></div>
|May get a themed fill.
|}
"#;
        let doc = render_fast(raw, &empty, Some("Themed room"));
        let Some(Block::Table { rows }) = doc.blocks.iter().find(|b| matches!(b, Block::Table { .. }))
        else {
            panic!("expected table: {:?}", doc.blocks);
        };
        assert!(rows.len() >= 3, "header+2 data rows: {rows:?}");
        let pillars = &rows[1];
        assert_eq!(pillars.cells.len(), 3, "Pillars must stay 3 columns: {pillars:?}");
        fn cell_text(c: &crate::document::TableCell) -> String {
            let mut out = String::new();
            fn walk(spans: &[Span], out: &mut String) {
                for sp in spans {
                    match sp {
                        Span::Text(t) | Span::Code(t) => out.push_str(t),
                        Span::Bold(i) | Span::Italic(i) | Span::Colored { inner: i, .. } => {
                            walk(i, out)
                        }
                        Span::Link { text, .. } => walk(text, out),
                    }
                }
            }
            walk(&c.spans, &mut out);
            out
        }
        let map = cell_text(&pillars.cells[1]);
        assert!(
            map.contains('\n') && map.lines().filter(|l| l.contains("..........")).count() >= 2,
            "Pillars map rows must stay separate: {map:?}"
        );
        assert!(
            map.lines().any(|l| l.trim() == "------------"),
            "top/bottom wall row: {map:?}"
        );
        let circular = &rows[2];
        assert_eq!(circular.cells.len(), 3, "{circular:?}");
        let cmap = cell_text(&circular.cells[1]);
        assert!(
            cmap.lines().any(|l| l.starts_with("  ---")),
            "leading spaces on circular map must survive: {cmap:?}"
        );
        assert!(
            cmap.lines().count() >= 5,
            "circular map height: {cmap:?}"
        );
    }

    #[test]
    fn ttymap_floatright_oracle_room_keeps_rows() {
        // Oracle (level) description: replacechars without rules=ttymap, plus
        // default=/newline= meta keys, {{monsym}}, nested in a floatright table.
        let mut templates = HashMap::new();
        templates.insert("monsym/oracle".into(), "{{brightblue|@}}".into());
        let raw = r#"==Description==
{|class="prettytable" style="width: 50px" class="wikitable floatright"
|
<div class="ttymap"><replacecharsblock>
default={{lightgray|$1}}
newline=<br>
|={{lightgray|&#124;}}
 ={{lightgray|&nbsp;}}
{=[[fountain|{{blue|<nowiki>{</nowiki>}}]]
@={{monsym|oracle}}
C=[[statue|{{white|C}}]]

-------------
|C.........C|
......C.....|
|...-----...|
|.....{.|...|
|..C|{@{|C...
|...|.{.|...|
|...-----...|
|.....C.....|
|C.........C|
-------------
</replacecharsblock></div>
|-
|The Oracle's room, with [[fountain]]s and centaur [[statue]]s.
|}

The level is a standard rooms-and-corridors level.
"#;
        let doc = render_fast(raw, &templates, Some("Oracle (level)"));
        let plain = doc.plain_text();
        assert!(
            doc.blocks
                .iter()
                .any(|b| matches!(b, Block::TtyMap { .. })),
            "expected TtyMap outside table: {:?}",
            doc.blocks
        );
        assert!(
            plain.lines().any(|l| l.trim() == "|C.........C|"),
            "map rows must stay intact: {plain}"
        );
        assert!(
            plain.lines().any(|l| l.contains("{@{")),
            "oracle @ and fountains: {plain}"
        );
        assert!(
            plain.contains("Oracle's room"),
            "caption preserved: {plain}"
        );
        assert!(
            !plain.contains("monsym"),
            "monsym must resolve, not leak: {plain}"
        );
        let Some(Block::TtyMap { rows }) = doc
            .blocks
            .iter()
            .find(|b| matches!(b, Block::TtyMap { .. }))
        else {
            panic!("expected TtyMap");
        };
        assert!(rows.len() >= 10, "expected full map height, got {}", rows.len());
        let you = rows.iter().flat_map(|r| r.iter()).find(|g| g.ch == '@');
        assert!(you.is_some(), "oracle @ missing: {rows:?}");
        assert_eq!(you.unwrap().color.as_deref(), Some("brightblue"));
    }

    #[test]
    fn ttymap_multi_char_grave_and_letter_remaps() {
        // Valley of the Dead style: multi-char `grave=` + A/C/D display remaps.
        let empty = HashMap::new();
        let raw = r#"
<div class="ttymap"><replacecharsblock rules="ttymap">
grave=[[graveyard|{{white|g}}{{white|r}}{{white|a}}{{white|v}}{{white|e}}]]
A={{brightcyan|A}}
a={{brightcyan|a}}
C={{yellow|B}}
c={{yellow|b}}
D={{brightmagenta|C}}
d={{brightmagenta|c}}

|---CCC---|.grave.|
|---AAAA--|--aaaa-|
|---DDDD--|--dddd-|
</replacecharsblock></div>
"#;
        let doc = render_fast(raw, &empty, Some("Valley of the Dead"));
        let plain = doc.plain_text();
        assert!(
            !plain.contains("grave="),
            "legend must not leak into map: {plain}"
        );
        assert!(
            plain.lines().any(|l| l.contains("|---BBB---|")),
            "C→yellow B: {plain}"
        );
        assert!(
            plain.lines().any(|l| l.contains("|.grave.|")),
            "multi-char grave→grave: {plain}"
        );
        assert!(
            plain.lines().any(|l| l.contains("|---AAAA--|")),
            "A stays A: {plain}"
        );
        assert!(
            plain.lines().any(|l| l.contains("|---CCCC--|")),
            "D→brightmagenta C: {plain}"
        );
        assert!(
            plain.lines().any(|l| l.contains("|--cccc-|")),
            "d→brightmagenta c: {plain}"
        );
        let Some(Block::TtyMap { rows }) = doc
            .blocks
            .iter()
            .find(|b| matches!(b, Block::TtyMap { .. }))
        else {
            panic!("expected TtyMap: {:?}", doc.blocks);
        };
        let grave_g = rows
            .iter()
            .flat_map(|r| r.iter())
            .find(|g| g.ch == 'g')
            .expect("grave g");
        assert_eq!(grave_g.color.as_deref(), Some("white"), "{grave_g:?}");
        let b = rows
            .iter()
            .flat_map(|r| r.iter())
            .find(|g| g.ch == 'B')
            .expect("remapped B");
        assert_eq!(b.color.as_deref(), Some("yellow"), "{b:?}");
        let cyan_a = rows
            .iter()
            .flat_map(|r| r.iter())
            .find(|g| g.ch == 'A')
            .expect("A");
        assert_eq!(cyan_a.color.as_deref(), Some("brightcyan"), "{cyan_a:?}");
    }

    #[test]
    fn upcoming_renders_body_not_just_label() {
        let empty = HashMap::new();
        let raw = "{{upcoming|NetHack 3.7.0|Per {{commit|9c554895b1af9fd67bd7f9d6aabb2158fff4289c}}, footrice wishes change.}}";
        let doc = render_fast(raw, &empty, Some("Wish"));
        assert!(
            doc.blocks
                .iter()
                .any(|b| matches!(b, Block::Callout { label, .. } if label == "upcoming")),
            "{:?}",
            doc.blocks
        );
        let plain = doc.plain_text();
        assert!(plain.contains("upcoming"), "{plain}");
        assert!(plain.contains("NetHack 3.7.0"), "{plain}");
        assert!(plain.contains("footrice"), "{plain}");
        assert!(
            plain.contains("9c554895") || plain.contains("commit"),
            "{plain}"
        );
        assert!(plain.contains('┌') && plain.contains('│'), "{plain}");
        assert!(
            !plain.trim().eq_ignore_ascii_case("upcoming")
                && !plain.contains("[upcoming]"),
            "should not collapse to a bare label: {plain}"
        );
    }

    #[test]
    fn message_keeps_angle_bracket_placeholders() {
        let empty = HashMap::new();
        let raw = r#"{{message|<An object/Objects> <has/have> vanished!|You applied or looted a cursed bag of holding, causing a known item(s) to disappear.{{refsrc|src/pickup.c|2810|nethack=5.0.0}}}}
{{message|You see <an object/objects> disappear!|As above, with an unidentified item(s) disappearing.{{refsrc|src/pickup.c|2812|nethack=5.0.0}}}}
"#;
        let doc = render_fast(raw, &empty, Some("Bag of holding"));
        let plain = doc.plain_text();
        assert!(
            plain.contains("<An object/Objects>"),
            "placeholder stripped: {plain}"
        );
        assert!(plain.contains("<has/have>"), "{plain}");
        assert!(plain.contains("<an object/objects>"), "{plain}");
        assert!(plain.contains("vanished!"), "{plain}");
        assert!(
            plain.contains("cursed bag of holding"),
            "explanation missing: {plain}"
        );
        assert!(plain.contains("unidentified"), "explanation missing: {plain}");
    }

    #[test]
    fn encyclopedia_renders_quote_and_attribution() {
        let empty = HashMap::new();
        let raw = r#"=== Gem or rock ===
{{encyclopedia|
The difference between false memories and true ones is the same as for jewels:  it is always the false ones that look the most real, the most brilliant.
|[ Salvador Dali ]
}}
"#;
        let doc = render_fast(raw, &empty, Some("Gem"));
        assert!(
            doc.blocks
                .iter()
                .any(|b| matches!(b, Block::Callout { label, .. } if label == "encyclopedia")),
            "{:?}",
            doc.blocks
        );
        let plain = doc.plain_text();
        assert!(plain.contains("false memories"), "{plain}");
        assert!(plain.contains("Salvador Dali"), "{plain}");
        assert!(plain.contains('┌') && plain.contains('│'), "{plain}");
        // Must not collapse to a bare page-title stub.
        assert!(!plain.lines().any(|l| l.trim() == "Gem"), "{plain}");
    }

    #[test]
    fn message_templates_form_definition_list() {
        let empty = HashMap::new();
        let raw = r#"==Messages==
{{message|You can't jump very far.|You attempted to #jump.}}
{{message|Too far!|Destination was too far.}}
"#;
        let doc = render_fast(raw, &empty, Some("Jumping"));
        let deflists: Vec<_> = doc
            .blocks
            .iter()
            .filter(|b| matches!(b, Block::DefList { .. }))
            .collect();
        assert_eq!(deflists.len(), 1, "{:?}", doc.blocks);
        let Block::DefList { items } = doc
            .blocks
            .iter()
            .find(|b| matches!(b, Block::DefList { .. }))
            .unwrap()
        else {
            panic!("expected DefList");
        };
        assert_eq!(items.len(), 2, "{items:?}");
        let plain = doc.plain_text();
        assert!(plain.contains("You can't jump very far."), "{plain}");
        assert!(plain.contains("Too far!"), "{plain}");
        assert!(plain.contains("You attempted to #jump."), "{plain}");
        // Must not smash into one run-on line.
        let msg_lines: Vec<_> = plain
            .lines()
            .filter(|l| l.contains("jump very far") || l.contains("Too far"))
            .collect();
        assert_eq!(msg_lines.len(), 2, "{plain}");
    }

    #[test]
    fn message_nowiki_pipes_survive() {
        let empty = HashMap::new();
        let raw = "{{message|Your <nowiki>[left |right |]</nowiki>leg is in no shape for jumping.|You have wounded legs.}}";
        let doc = render_fast(raw, &empty, Some("Jumping"));
        let plain = doc.plain_text();
        assert!(
            plain.contains("[left |right |]"),
            "nowiki pipes should remain: {plain}"
        );
        assert!(plain.contains("wounded legs"), "{plain}");
        assert!(
            !plain.contains("Your — right"),
            "must not split on nowiki pipe: {plain}"
        );
    }

    #[test]
    fn frac_and_math_and_mdash() {
        let empty = HashMap::new();
        let doc = render_fast(
            "odds {{frac|50}} and {{frac|3|4}}; weight <math>15 + (\\frac{cwgt}{4} + 1)</math>&mdash;yes",
            &empty,
            None,
        );
        let plain = doc.plain_text();
        assert!(plain.contains("1/50"), "{plain}");
        assert!(plain.contains("3/4"), "{plain}");
        assert!(plain.contains("(cwgt)/(4)") || plain.contains("cwgt"), "{plain}");
        assert!(plain.contains('—'), "{plain}");
        assert!(!plain.contains("mdash"), "{plain}");
    }

    #[test]
    fn cleans_xml_stripped_noinclude() {
        let mut templates = HashMap::new();
        templates.insert(
            "monsym/dingo".into(),
            "{{yellow|d}}noinclude[[Category:Monster symbols|x]]/noinclude".into(),
        );
        let doc = render_fast("{{monsym|dingo}}", &templates, None);
        let plain = doc.plain_text();
        assert!(plain.contains('d'), "{plain}");
        assert!(!plain.contains("noinclude"), "{plain}");
        assert!(!plain.contains("Category"), "{plain}");
    }
}
