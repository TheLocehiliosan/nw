//! Lay out a Document into terminal rows with link hit-testing.

use crate::document::{Block, Document, LinkTarget, MapGlyph, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Debug, Clone)]
pub struct Cell {
    pub ch: char,
    pub bold: bool,
    pub italic: bool,
    pub link_idx: Option<usize>,
    /// Wiki color name (`red`, `lightgray`, …) for tty maps.
    pub color: Option<String>,
    /// Header cell of the focused table column (sort UI).
    pub highlight: bool,
    /// Alternate body-row band (for optional zebra striping in the TUI).
    pub stripe: bool,
}

#[derive(Debug, Clone)]
pub struct TableHit {
    /// Index among tables on the page (0-based).
    pub table_idx: usize,
    /// Index into `Document.blocks`.
    pub block_idx: usize,
    /// Inclusive start layout row (top border).
    pub start_row: usize,
    /// Exclusive end layout row (after bottom border).
    pub end_row: usize,
    pub ncols: usize,
    /// Plain header labels (first header row), one per column.
    pub headers: Vec<String>,
}

/// Optional table column focus / sort markers while laying out.
#[derive(Debug, Clone, Copy)]
pub struct TableLayoutFocus {
    pub table_idx: usize,
    pub focus_col: usize,
    pub sort_col: Option<usize>,
    pub ascending: bool,
}

#[derive(Debug, Clone)]
pub struct LinkHit {
    #[allow(dead_code)]
    pub label: String,
    pub target: LinkTarget,
}

#[derive(Debug, Clone)]
pub struct HeadingHit {
    pub level: u8,
    pub title: String,
    /// First layout row of this heading.
    pub row: usize,
}

#[derive(Debug, Clone)]
pub struct Layout {
    pub rows: Vec<Vec<Cell>>,
    pub links: Vec<LinkHit>,
    pub headings: Vec<HeadingHit>,
    pub tables: Vec<TableHit>,
    #[allow(dead_code)]
    pub width: usize,
}

impl Layout {
    pub fn height(&self) -> usize {
        self.rows.len()
    }

    pub fn max_row_width(&self) -> usize {
        self.rows.iter().map(|r| row_width(r)).max().unwrap_or(0)
    }
}

fn row_width(row: &[Cell]) -> usize {
    row.iter().map(|c| c.ch.width().unwrap_or(0)).sum()
}

pub fn layout_document(doc: &Document, wrap_width: usize) -> Layout {
    layout_document_with(doc, wrap_width, None)
}

pub fn layout_document_with(
    doc: &Document,
    wrap_width: usize,
    table_focus: Option<TableLayoutFocus>,
) -> Layout {
    let wrap_width = wrap_width.max(20);
    let mut rows: Vec<Vec<Cell>> = Vec::new();
    let mut links: Vec<LinkHit> = Vec::new();
    let mut headings: Vec<HeadingHit> = Vec::new();
    let mut tables: Vec<TableHit> = Vec::new();

    for (block_idx, block) in doc.blocks.iter().enumerate() {
        match block {
            Block::Empty => rows.push(Vec::new()),
            Block::Rule => {
                rows.push(repeat_cell('─', wrap_width));
            }
            Block::Notice { text } => {
                push_wrapped(
                    &mut rows,
                    &mut links,
                    &[Span::Text(format!("※ {text}"))],
                    wrap_width,
                    0,
                    false,
                    true,
                    None,
                );
                rows.push(Vec::new());
            }
            Block::Heading { level, spans } => {
                let prefix = match level {
                    1 => "# ",
                    2 => "## ",
                    3 => "### ",
                    _ => "#### ",
                };
                headings.push(HeadingHit {
                    level: *level,
                    title: spans_to_plain(spans),
                    row: rows.len(),
                });
                let mut combined = vec![Span::Text(prefix.into())];
                combined.extend(spans.clone());
                push_wrapped(
                    &mut rows,
                    &mut links,
                    &combined,
                    wrap_width,
                    0,
                    true,
                    false,
                    None,
                );
                rows.push(Vec::new());
            }
            Block::Paragraph { spans } => {
                push_wrapped(
                    &mut rows,
                    &mut links,
                    spans,
                    wrap_width,
                    0,
                    false,
                    false,
                    None,
                );
                rows.push(Vec::new());
            }
            Block::Pre { lines } => {
                for line in lines {
                    let mut flat = Vec::new();
                    flatten(line, &mut links, &mut flat, false, false, None);
                    let row: Vec<Cell> = flat
                        .into_iter()
                        .map(|(ch, bold, italic, link_idx, color)| Cell {
                            ch,
                            bold,
                            italic,
                            link_idx,
                            color,
                            highlight: false,
                            stripe: false,
                        })
                        .collect();
                    rows.push(row);
                }
                rows.push(Vec::new());
            }
            Block::TtyMap { rows: map_rows } => {
                for map_row in map_rows {
                    rows.push(map_row.iter().map(cell_from_glyph).collect());
                }
                rows.push(Vec::new());
            }
            Block::List { ordered, items } => {
                for (i, item) in items.iter().enumerate() {
                    let bullet = if *ordered {
                        format!("{}. ", i + 1)
                    } else {
                        "• ".into()
                    };
                    let hang = UnicodeWidthStr::width(bullet.as_str());
                    let mut combined = vec![Span::Text(bullet)];
                    combined.extend(item.clone());
                    push_wrapped(
                        &mut rows,
                        &mut links,
                        &combined,
                        wrap_width,
                        hang,
                        false,
                        false,
                        None,
                    );
                }
                rows.push(Vec::new());
            }
            Block::DefList { items } => {
                for (term, def) in items {
                    push_wrapped(
                        &mut rows,
                        &mut links,
                        term,
                        wrap_width,
                        0,
                        true,
                        false,
                        None,
                    );
                    if !def.is_empty() {
                        let mut combined = vec![Span::Text("  ".into())];
                        combined.extend(def.clone());
                        push_wrapped(
                            &mut rows,
                            &mut links,
                            &combined,
                            wrap_width,
                            2,
                            false,
                            false,
                            None,
                        );
                    }
                    rows.push(Vec::new());
                }
            }
            Block::Table { rows: table_rows } => {
                let start_row = rows.len();
                let table_idx = tables.len();
                let focus = table_focus.filter(|f| f.table_idx == table_idx);
                let headers = first_header_labels(table_rows);
                let ncols = layout_table(
                    &mut rows,
                    &mut links,
                    table_rows,
                    wrap_width,
                    focus,
                );
                tables.push(TableHit {
                    table_idx,
                    block_idx,
                    start_row,
                    end_row: rows.len(),
                    ncols,
                    headers,
                });
                rows.push(Vec::new());
            }
            Block::Callout {
                label,
                title,
                body,
            } => {
                layout_callout(&mut rows, &mut links, label, title, body, wrap_width);
                rows.push(Vec::new());
            }
        }
    }

    Layout {
        rows,
        links,
        headings,
        tables,
        width: wrap_width,
    }
}

fn first_header_labels(table_rows: &[crate::document::TableRow]) -> Vec<String> {
    let Some(header) = table_rows.iter().find(|r| r.is_header) else {
        return Vec::new();
    };
    header
        .cells
        .iter()
        .map(|c| spans_to_plain(&c.spans))
        .collect()
}

fn layout_callout(
    rows: &mut Vec<Vec<Cell>>,
    links: &mut Vec<LinkHit>,
    label: &str,
    title: &[Span],
    body: &[Span],
    wrap_width: usize,
) {
    // Equal left/right margin so the box sits centered in the content width.
    const INDENT: usize = 2;
    let outer = wrap_width.saturating_sub(INDENT * 2).max(16);
    let inner = outer.saturating_sub(4).max(8); // content between "│ " and " │"

    let title_plain = spans_to_plain(title);
    let mut label_bit = if title_plain.is_empty() {
        format!("─ {label} ")
    } else {
        format!("─ {label}: {title_plain} ")
    };
    // Keep header from overflowing the top border.
    while UnicodeWidthStr::width(label_bit.as_str()) + 2 > outer && label_bit.len() > 4 {
        label_bit.pop();
    }
    if !label_bit.ends_with(' ') {
        label_bit.push(' ');
    }
    let fill = outer
        .saturating_sub(2)
        .saturating_sub(UnicodeWidthStr::width(label_bit.as_str()));

    let mut top = repeat_cell(' ', INDENT);
    top.push(cell('┌'));
    for ch in label_bit.chars() {
        top.push(cell(ch));
    }
    for _ in 0..fill {
        top.push(cell('─'));
    }
    top.push(cell('┐'));
    rows.push(top);

    // Title (version) is shown in the top border; body fills the box.
    // If there is a title but no body, still emit a linked title line inside
    // so the version remains clickable.
    let content: Vec<Span> = if !body.is_empty() {
        body.to_vec()
    } else {
        title.to_vec()
    };

    let italic = label == "encyclopedia";
    let mut inner_rows: Vec<Vec<Cell>> = Vec::new();
    if content.is_empty() {
        inner_rows.push(Vec::new());
    } else {
        push_wrapped(
            &mut inner_rows,
            links,
            &content,
            inner,
            0,
            false,
            italic,
            None,
        );
    }

    for mut line in inner_rows {
        // Right-align encyclopedia attributions like "[ Salvador Dali ]".
        if label == "encyclopedia" {
            let plain: String = line.iter().map(|c| c.ch).collect();
            let trimmed = plain.trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                let w = row_width(&line);
                if w < inner {
                    let mut padded = repeat_cell(' ', inner - w);
                    padded.append(&mut line);
                    line = padded;
                }
            }
        }
        let mut row = repeat_cell(' ', INDENT);
        row.push(cell('│'));
        row.push(cell(' '));
        let content_start = row.len();
        row.extend(line);
        let used = row_width(&row[content_start..]);
        for _ in 0..inner.saturating_sub(used) {
            row.push(cell(' '));
        }
        row.push(cell(' '));
        row.push(cell('│'));
        rows.push(row);
    }

    let mut bot = repeat_cell(' ', INDENT);
    bot.push(cell('└'));
    for _ in 0..outer.saturating_sub(2) {
        bot.push(cell('─'));
    }
    bot.push(cell('┘'));
    rows.push(bot);
}

fn layout_table(
    rows: &mut Vec<Vec<Cell>>,
    links: &mut Vec<LinkHit>,
    table_rows: &[crate::document::TableRow],
    wrap_width: usize,
    focus: Option<TableLayoutFocus>,
) -> usize {
    if table_rows.is_empty() {
        return 0;
    }
    let ncols = table_rows
        .iter()
        .map(|r| r.cells.len())
        .max()
        .unwrap_or(0);
    if ncols == 0 {
        return 0;
    }

    let mut natural = vec![0usize; ncols];
    for r in table_rows {
        for (i, table_cell) in r.cells.iter().enumerate() {
            let text = spans_to_plain(&table_cell.spans);
            // Multi-line cells (ttymaps in a Map column) size to the longest
            // line — not the sum of all rows smashed together.
            let cell_w = text
                .lines()
                .map(UnicodeWidthStr::width)
                .max()
                .unwrap_or(0);
            natural[i] = natural[i].max(cell_w);
        }
    }
    // Room for " ↑" / " ↓" on the sorted header.
    if let Some(f) = focus {
        if let Some(sc) = f.sort_col {
            if sc < natural.len() {
                natural[sc] = natural[sc].saturating_add(2);
            }
        }
    }
    let col_w = allocate_col_widths(&natural, wrap_width);

    let hline = |left: char, mid: char, right: char| -> Vec<Cell> {
        let mut sep = vec![cell(left)];
        for (ci, w) in col_w.iter().enumerate() {
            for _ in 0..(w + 2) {
                sep.push(cell('─'));
            }
            sep.push(cell(if ci + 1 == ncols { right } else { mid }));
        }
        sep
    };

    rows.push(hline('┌', '┬', '┐'));
    // Wish-style tables mark every stub column with `!` (is_header). Only put the
    // mid-rule after the leading header block — not after every `!` row (that
    // looked like an empty final row before the bottom border).
    let sep_after = table_rows
        .iter()
        .position(|r| !r.is_header)
        .map(|i| i.saturating_sub(1))
        .unwrap_or(0);
    let mut saw_header = false;
    let mut body_idx = 0usize;
    for (row_idx, row) in table_rows.iter().enumerate() {
        // Wrap each cell to its column width; a logical row may span several lines.
        let mut wrapped_cols: Vec<Vec<Vec<Cell>>> = Vec::with_capacity(ncols);
        let mut row_height = 1usize;
        let is_first_header = row.is_header && !saw_header;
        if row.is_header {
            saw_header = true;
        }
        // Stripe odd body rows (0-based: 1, 3, …) — draw enables when zebra is on.
        let stripe_row = !row.is_header && body_idx % 2 == 1;
        if !row.is_header {
            body_idx += 1;
        }
        for (ci, width) in col_w.iter().enumerate() {
            let owned_spans: Option<Vec<Span>> = match (is_first_header, focus, row.cells.get(ci)) {
                (true, Some(f), Some(c)) if f.sort_col == Some(ci) => {
                    let mut s = c.spans.clone();
                    let arrow = if f.ascending { " ↑" } else { " ↓" };
                    s.push(Span::Text(arrow.into()));
                    Some(s)
                }
                _ => None,
            };
            let cell_spans: &[Span] = match &owned_spans {
                Some(s) => s.as_slice(),
                None => row
                    .cells
                    .get(ci)
                    .map(|c| c.spans.as_slice())
                    .unwrap_or(&[]),
            };
            let width = (*width).max(1);
            let mut lines = Vec::new();
            if cell_spans.is_empty() {
                lines.push(Vec::new());
            } else {
                // Skill-table cells hold multiple `• …` lines; hang each bullet
                // so wraps align under the text, not under the bullet.
                push_wrapped_cell(
                    &mut lines,
                    links,
                    cell_spans,
                    width,
                    row.is_header,
                );
                if lines.is_empty() {
                    lines.push(Vec::new());
                }
            }
            // Mark focused header column for reverse-video in the TUI.
            if is_first_header {
                if let Some(f) = focus {
                    if f.focus_col == ci {
                        for line in &mut lines {
                            for c in line.iter_mut() {
                                c.highlight = true;
                            }
                        }
                    }
                }
            }
            row_height = row_height.max(lines.len());
            wrapped_cols.push(lines);
        }

        for line_idx in 0..row_height {
            let mut line = vec![cell('│')];
            for (ci, col_lines) in wrapped_cols.iter().enumerate() {
                let mut gap = cell(' ');
                gap.stripe = stripe_row;
                line.push(gap);
                let before = line.len();
                if let Some(content) = col_lines.get(line_idx) {
                    for mut c in content.iter().cloned() {
                        c.stripe = stripe_row;
                        line.push(c);
                    }
                }
                let used = row_width(&line[before..]);
                let pad_highlight = col_lines
                    .first()
                    .and_then(|l| l.first())
                    .map(|c| c.highlight)
                    .unwrap_or(false);
                for _ in 0..col_w[ci].saturating_sub(used) {
                    let mut pad = cell(' ');
                    pad.highlight = pad_highlight;
                    pad.stripe = stripe_row;
                    line.push(pad);
                }
                let mut gap2 = cell(' ');
                gap2.stripe = stripe_row;
                line.push(gap2);
                line.push(cell('│'));
            }
            rows.push(line);
        }

        if row_idx == sep_after && table_rows.len() > 1 {
            rows.push(hline('├', '┼', '┤'));
        }
    }
    rows.push(hline('└', '┴', '┘'));
    ncols
}

/// Fit column widths into `wrap_width`, shrinking the widest columns first.
fn allocate_col_widths(natural: &[usize], wrap_width: usize) -> Vec<usize> {
    let ncols = natural.len();
    // Leading border + per column: " " + content + " " + border
    let overhead = 1 + ncols * 3;
    let budget = wrap_width.saturating_sub(overhead).max(ncols);
    let mut widths: Vec<usize> = natural.iter().map(|w| (*w).max(1)).collect();
    let mut sum: usize = widths.iter().sum();
    while sum > budget {
        let Some((idx, _)) = widths
            .iter()
            .enumerate()
            .filter(|(_, w)| **w > 1)
            .max_by_key(|(_, w)| *w)
        else {
            break;
        };
        widths[idx] -= 1;
        sum -= 1;
    }
    widths
}

fn cell(ch: char) -> Cell {
    Cell {
        ch,
        bold: false,
        italic: false,
        link_idx: None,
        color: None,
        highlight: false,
        stripe: false,
    }
}

fn cell_from_glyph(g: &MapGlyph) -> Cell {
    Cell {
        ch: g.ch,
        bold: false,
        italic: false,
        link_idx: None,
        color: g.color.clone(),
        highlight: false,
        stripe: false,
    }
}

fn repeat_cell(ch: char, n: usize) -> Vec<Cell> {
    (0..n).map(|_| cell(ch)).collect()
}

fn spans_to_plain(spans: &[Span]) -> String {
    let mut s = String::new();
    walk_plain(spans, &mut s);
    s
}

fn walk_plain(spans: &[Span], s: &mut String) {
    for sp in spans {
        match sp {
            Span::Text(t) | Span::Code(t) => s.push_str(t),
            Span::Bold(i) | Span::Italic(i) | Span::Colored { inner: i, .. } => {
                walk_plain(i, s)
            }
            Span::Link { text, .. } => walk_plain(text, s),
        }
    }
}

/// Wrap a table cell, applying list hang-indent to each `• …` line.
///
/// Soft newlines inside a bullet item (e.g. Alchemy `<br/>`) inherit the
/// current bullet's hang so wraps stay under the text, not under `•`.
fn push_wrapped_cell(
    rows: &mut Vec<Vec<Cell>>,
    links: &mut Vec<LinkHit>,
    spans: &[Span],
    width: usize,
    bold: bool,
) {
    let mut active_hang = 0usize;
    for segment in split_spans_on_newlines(spans) {
        if segment.is_empty() {
            rows.push(Vec::new());
            continue;
        }
        let bullet_hang = leading_bullet_hang(&segment);
        if bullet_hang > 0 {
            active_hang = bullet_hang;
        }
        let hang = if bullet_hang > 0 {
            bullet_hang
        } else {
            active_hang
        };
        // Soft-newline continuations don't start with `•`, so indent the first
        // line too (push_wrapped only hangs on wrap otherwise).
        if bullet_hang == 0 && hang > 0 {
            let mut prefixed = Vec::with_capacity(segment.len() + 1);
            prefixed.push(Span::Text(" ".repeat(hang)));
            prefixed.extend(segment);
            push_wrapped(rows, links, &prefixed, width, hang, bold, false, None);
        } else {
            push_wrapped(rows, links, &segment, width, hang, bold, false, None);
        }
    }
}

fn split_spans_on_newlines(spans: &[Span]) -> Vec<Vec<Span>> {
    let mut out: Vec<Vec<Span>> = vec![Vec::new()];
    for sp in spans {
        match sp {
            Span::Text(t) if t.contains('\n') => {
                let mut parts = t.split('\n');
                if let Some(first) = parts.next() {
                    if !first.is_empty() {
                        out.last_mut().unwrap().push(Span::Text(first.into()));
                    }
                }
                for part in parts {
                    out.push(Vec::new());
                    if !part.is_empty() {
                        out.last_mut().unwrap().push(Span::Text(part.into()));
                    }
                }
            }
            other => out.last_mut().unwrap().push(other.clone()),
        }
    }
    out
}

fn leading_bullet_hang(spans: &[Span]) -> usize {
    let mut lead = String::new();
    for sp in spans {
        match sp {
            Span::Text(t) | Span::Code(t) => {
                lead.push_str(t);
                break;
            }
            Span::Bold(i) | Span::Italic(i) | Span::Colored { inner: i, .. } => {
                if let Some(h) = leading_bullet_hang_inner(i) {
                    return h;
                }
            }
            Span::Link { text, .. } => {
                if let Some(h) = leading_bullet_hang_inner(text) {
                    return h;
                }
            }
        }
        if !lead.is_empty() {
            break;
        }
    }
    bullet_prefix_width(&lead)
}

fn leading_bullet_hang_inner(spans: &[Span]) -> Option<usize> {
    let h = leading_bullet_hang(spans);
    if h > 0 {
        Some(h)
    } else {
        None
    }
}

fn bullet_prefix_width(s: &str) -> usize {
    if let Some(rest) = s.strip_prefix("• ") {
        let _ = rest;
        UnicodeWidthStr::width("• ")
    } else if s.starts_with('•') {
        UnicodeWidthStr::width("•")
    } else {
        0
    }
}

fn push_wrapped(
    rows: &mut Vec<Vec<Cell>>,
    links: &mut Vec<LinkHit>,
    spans: &[Span],
    width: usize,
    hang: usize,
    bold: bool,
    italic: bool,
    link_idx: Option<usize>,
) {
    let mut flat = Vec::new();
    flatten(spans, links, &mut flat, bold, italic, link_idx);
    let hang = hang.min(width.saturating_sub(1));

    let mut row: Vec<Cell> = Vec::new();
    let mut row_w = 0usize;
    let mut i = 0usize;
    let mut on_hang_line = false;

    let begin_hang = |row: &mut Vec<Cell>, row_w: &mut usize, on_hang_line: &mut bool| {
        row.clear();
        for _ in 0..hang {
            row.push(cell(' '));
        }
        *row_w = hang;
        *on_hang_line = hang > 0;
    };

    while i < flat.len() {
        let (ch, b, it, link, color) = flat[i].clone();
        let cw = ch.width().unwrap_or(0);

        // Soft newlines inside a paragraph (rare) force a break.
        if ch == '\n' {
            rows.push(std::mem::take(&mut row));
            begin_hang(&mut row, &mut row_w, &mut on_hang_line);
            i += 1;
            continue;
        }

        if row_w + cw <= width {
            row.push(Cell {
                ch,
                bold: b,
                italic: it,
                link_idx: link,
                color,
                highlight: false,
                stripe: false,
            });
            row_w += cw;
            i += 1;
            continue;
        }

        // Character does not fit on this row.
        if ch.is_whitespace() {
            // Drop wrapping whitespace; start a hanging continuation line.
            rows.push(std::mem::take(&mut row));
            begin_hang(&mut row, &mut row_w, &mut on_hang_line);
            i += 1;
            continue;
        }

        // Prefer breaking at the last whitespace beyond the hang indent.
        let min_break = if on_hang_line { hang } else { 0 };
        if let Some(break_at) = row
            .iter()
            .enumerate()
            .rev()
            .find(|(idx, c)| *idx >= min_break && c.ch.is_whitespace())
            .map(|(idx, _)| idx)
        {
            let mut next = row.split_off(break_at);
            while next.first().is_some_and(|c| c.ch.is_whitespace()) {
                next.remove(0);
            }
            rows.push(std::mem::take(&mut row));
            begin_hang(&mut row, &mut row_w, &mut on_hang_line);
            row.extend(next);
            row_w = row_width(&row);
            // Retry current character on the new row.
            continue;
        }

        // No whitespace break point: hard-break (word longer than width).
        if row_w > hang || (!on_hang_line && !row.is_empty()) {
            rows.push(std::mem::take(&mut row));
            begin_hang(&mut row, &mut row_w, &mut on_hang_line);
            continue;
        }

        // Single glyph wider than the remaining width — still emit it.
        row.push(Cell {
            ch,
            bold: b,
            italic: it,
            link_idx: link,
            color,
            highlight: false,
            stripe: false,
        });
        row_w += cw;
        i += 1;
    }
    if !row.is_empty() || rows.is_empty() {
        // Don't leave a hang-only blank trail after a wrap.
        if !(on_hang_line && row.iter().all(|c| c.ch == ' ')) {
            rows.push(row);
        }
    }
}

/// Flattened span char: (ch, bold, italic, link_idx, color).
type FlatChar = (char, bool, bool, Option<usize>, Option<String>);

fn flatten(
    spans: &[Span],
    links: &mut Vec<LinkHit>,
    out: &mut Vec<FlatChar>,
    bold: bool,
    italic: bool,
    link_idx: Option<usize>,
) {
    flatten_colored(spans, links, out, bold, italic, link_idx, None);
}

fn flatten_colored(
    spans: &[Span],
    links: &mut Vec<LinkHit>,
    out: &mut Vec<FlatChar>,
    bold: bool,
    italic: bool,
    link_idx: Option<usize>,
    color: Option<String>,
) {
    for sp in spans {
        match sp {
            Span::Text(t) => {
                for ch in t.chars() {
                    out.push((ch, bold, italic, link_idx, color.clone()));
                }
            }
            Span::Code(t) => {
                for ch in t.chars() {
                    out.push((ch, bold, true, link_idx, color.clone()));
                }
            }
            Span::Bold(inner) => {
                flatten_colored(inner, links, out, true, italic, link_idx, color.clone())
            }
            Span::Italic(inner) => {
                flatten_colored(inner, links, out, bold, true, link_idx, color.clone())
            }
            Span::Colored {
                color: c,
                inner,
            } => flatten_colored(inner, links, out, bold, italic, link_idx, Some(c.clone())),
            Span::Link { text, target } => {
                let label = spans_to_plain(text);
                let idx = links.len();
                links.push(LinkHit {
                    label,
                    target: target.clone(),
                });
                flatten_colored(text, links, out, bold, italic, Some(idx), color.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{Block, Document, Span};

    fn plain_rows(rows: &[Vec<Cell>]) -> Vec<String> {
        rows.iter()
            .map(|r| r.iter().map(|c| c.ch).collect())
            .collect()
    }

    #[test]
    fn wraps_on_word_boundaries() {
        let doc = Document {
            blocks: vec![Block::Paragraph {
                spans: vec![Span::Text(
                    "alpha beta gamma delta epsilon".into(),
                )],
            }],
        };
        let layout = layout_document(&doc, 12);
        let lines = plain_rows(&layout.rows);
        // Every non-empty line should be whole words — no mid-word splits.
        for line in &lines {
            let trimmed = line.trim_end();
            if trimmed.is_empty() {
                continue;
            }
            assert!(
                !trimmed.ends_with('-') || trimmed.contains(' '),
                "unexpected hard-hyphen wrap: {lines:?}"
            );
            for word in ["alpha", "beta", "gamma", "delta", "epsilon"] {
                // A line must not contain a proper prefix/suffix fragment alone.
                if trimmed.contains(word) {
                    assert!(
                        trimmed.split_whitespace().any(|w| w == word),
                        "word {word} split across lines: {lines:?}"
                    );
                }
            }
        }
        let joined = lines.join(" ");
        for word in ["alpha", "beta", "gamma", "delta", "epsilon"] {
            assert!(joined.contains(word), "{joined}");
        }
    }

    #[test]
    fn long_word_hard_breaks() {
        let doc = Document {
            blocks: vec![Block::Paragraph {
                spans: vec![Span::Text("short supercalifragilistic".into())],
            }],
        };
        let layout = layout_document(&doc, 10);
        let lines = plain_rows(&layout.rows);
        assert!(lines.iter().any(|l| l.contains("short")), "{lines:?}");
        // Overlong token may split, but "short" stays intact on its own line/area.
        assert!(
            lines.iter().any(|l| l.split_whitespace().any(|w| w == "short")),
            "{lines:?}"
        );
    }

    #[test]
    fn headings_are_indexed_for_outline() {
        let doc = Document {
            blocks: vec![
                Block::Paragraph {
                    spans: vec![Span::Text("intro".into())],
                },
                Block::Heading {
                    level: 2,
                    spans: vec![Span::Text("Generation".into())],
                },
                Block::Paragraph {
                    spans: vec![Span::Text("body".into())],
                },
                Block::Heading {
                    level: 3,
                    spans: vec![Span::Text("Details".into())],
                },
            ],
        };
        let layout = layout_document(&doc, 40);
        assert_eq!(layout.headings.len(), 2);
        assert_eq!(layout.headings[0].title, "Generation");
        assert_eq!(layout.headings[0].level, 2);
        assert_eq!(layout.headings[1].title, "Details");
        assert_eq!(layout.headings[1].level, 3);
        assert!(layout.headings[0].row < layout.headings[1].row);
    }

    #[test]
    fn table_cells_wrap_within_terminal_width() {
        use crate::document::{TableCell, TableRow};
        let long = "fire resistance, cold resistance, shock resistance, sleep resistance, poison resistance, acid resistance, stoning resistance";
        let doc = Document {
            blocks: vec![Block::Table {
                rows: vec![
                    TableRow {
                        is_header: true,
                        cells: vec![TableCell {
                            spans: vec![Span::Text("Gelatinous cube".into())],
                            colspan: 2,
                        }],
                    },
                    TableRow {
                        is_header: false,
                        cells: vec![
                            TableCell {
                                spans: vec![Span::Bold(vec![Span::Text("Resistances".into())])],
                                colspan: 1,
                            },
                            TableCell {
                                spans: vec![Span::Text(long.into())],
                                colspan: 1,
                            },
                        ],
                    },
                ],
            }],
        };
        let width = 40;
        let layout = layout_document(&doc, width);
        let lines = plain_rows(&layout.rows);
        assert!(
            lines.iter().all(|l| UnicodeWidthStr::width(l.as_str()) <= width),
            "table exceeded width {width}: {lines:?}"
        );
        let joined = lines.join(" ");
        assert!(joined.contains("Resistances"), "{lines:?}");
        assert!(joined.contains("fire resistance"), "{lines:?}");
        assert!(joined.contains("stoning resistance"), "{lines:?}");
        // Long value should wrap onto more than one content line.
        let content_lines = lines
            .iter()
            .filter(|l| l.contains('│') && l.contains("resistance") || l.contains("Resistances"))
            .count();
        assert!(content_lines >= 2, "expected wrapped value lines: {lines:?}");
    }

    #[test]
    fn callout_renders_indented_box() {
        let doc = Document {
            blocks: vec![Block::Callout {
                label: "upcoming".into(),
                title: vec![Span::Text("NetHack 3.7.0".into())],
                body: vec![Span::Text(
                    "Per commit abcdef12, footrice wishes change for the hero without gloves."
                        .into(),
                )],
            }],
        };
        let layout = layout_document(&doc, 36);
        let lines: Vec<String> = plain_rows(&layout.rows)
            .into_iter()
            .filter(|l| !l.is_empty())
            .collect();
        assert!(lines[0].starts_with("  ┌─ upcoming:"), "{lines:?}");
        assert!(lines[0].ends_with('┐'), "{lines:?}");
        assert!(lines.len() >= 3, "{lines:?}");
        for mid in &lines[1..lines.len() - 1] {
            assert!(mid.starts_with("  │ "), "{lines:?}");
            assert!(mid.ends_with('│'), "{lines:?}");
        }
        assert!(lines.last().unwrap().starts_with("  └"), "{lines:?}");
        assert!(lines.last().unwrap().ends_with('┘'), "{lines:?}");
        // Equal left/right indent: box width == wrap_width - 2*indent.
        let width = 36usize;
        let indent = 2usize;
        for line in &lines {
            assert!(line.starts_with("  "), "{lines:?}");
            assert_eq!(
                UnicodeWidthStr::width(line.as_str()),
                width - indent,
                "expected centered box width {}: {lines:?}",
                width - indent
            );
        }
    }

    #[test]
    fn table_bullet_soft_newline_inherits_hang() {
        // Alchemy `<br/>` splits a bullet item across lines without a new `•`.
        use crate::document::{TableCell, TableRow};
        let doc = Document {
            blocks: vec![Block::Table {
                rows: vec![TableRow {
                    is_header: false,
                    cells: vec![TableCell {
                        spans: vec![
                            Span::Text(
                                "• (healing, extra healing, or full healing) + \n(blindness, confusion, or hallucination)"
                                    .into(),
                            ),
                        ],
                        colspan: 1,
                    }],
                }],
            }],
        };
        let layout = layout_document(&doc, 36);
        let lines = plain_rows(&layout.rows);
        let cont = lines
            .iter()
            .find(|l| l.contains("blindness"))
            .unwrap_or_else(|| panic!("expected wrap/continuation: {lines:?}"));
        let cell = cont
            .split('│')
            .find(|p| p.contains("blindness"))
            .unwrap_or("");
        assert!(
            cell.starts_with("  (blindness") || cell.starts_with("   (blindness"),
            "soft newline after bullet should hang: {cell:?} in {lines:?}"
        );
        assert!(!cell.trim_start().starts_with('•'), "{cell:?}");
    }

    #[test]
    fn table_header_rule_once_not_after_every_bang_row() {
        // Wish tables use `!` on every stub column; only one mid-rule.
        use crate::document::{TableCell, TableRow};
        let cell = |t: &str| TableCell {
            spans: vec![Span::Text(t.into())],
            colspan: 1,
        };
        let doc = Document {
            blocks: vec![Block::Table {
                rows: vec![
                    TableRow {
                        is_header: true,
                        cells: vec![cell("Enchantment"), cell("+0"), cell("+1")],
                    },
                    TableRow {
                        is_header: true,
                        cells: vec![cell("Success rate"), cell("1"), cell("1")],
                    },
                    TableRow {
                        is_header: true,
                        cells: vec![cell("Average"), cell("0.0"), cell("1.0")],
                    },
                ],
            }],
        };
        let layout = layout_document(&doc, 40);
        let lines: Vec<_> = plain_rows(&layout.rows)
            .into_iter()
            .filter(|l| !l.is_empty())
            .collect();
        let mid = lines.iter().filter(|l| l.contains('├')).count();
        assert_eq!(
            mid, 1,
            "expected one header separator, got {mid} in {lines:?}"
        );
        assert!(
            lines.last().is_some_and(|l| l.contains('└')),
            "bottom border: {lines:?}"
        );
        // No mid-rule immediately before bottom (empty final row look).
        assert!(
            lines[lines.len() - 2].contains("Average") || lines[lines.len() - 2].contains("0.0"),
            "row before bottom should be data, not a rule: {lines:?}"
        );
    }

    #[test]
    fn table_bullet_lines_hang_indent_on_wrap() {
        use crate::document::{TableCell, TableRow};
        let long = "Weapons: short sword, mace, spear, trident, shuriken, and more gear";
        let doc = Document {
            blocks: vec![Block::Table {
                rows: vec![TableRow {
                    is_header: false,
                    cells: vec![
                        TableCell {
                            spans: vec![Span::Text("Basic".into())],
                            colspan: 1,
                        },
                        TableCell {
                            spans: vec![
                                Span::Text(format!("• {long}")),
                                Span::Text("\n".into()),
                                Span::Text("• Combat: bare hands, riding".into()),
                            ],
                            colspan: 1,
                        },
                    ],
                }],
            }],
        };
        let layout = layout_document(&doc, 42);
        let lines = plain_rows(&layout.rows);
        assert!(
            lines.iter().any(|l| l.contains('•') && l.contains("Weapons")),
            "{lines:?}"
        );
        // Continuation: after `│ ` gap, hang of "• " (2 spaces) then text — no bullet.
        let cont = lines
            .iter()
            .find(|l| l.contains("spear"))
            .unwrap_or_else(|| panic!("wrapped spear line: {lines:?}"));
        let skills = cont
            .split('│')
            .find(|p| p.contains("spear"))
            .unwrap_or("");
        // gap (1) + hang (2) → at least 3 leading spaces before "spear"
        assert!(
            skills.starts_with("   spear"),
            "continuation should hang under bullet text, got {skills:?} in {lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.contains('•') && l.contains("Combat")),
            "{lines:?}"
        );
    }

    #[test]
    fn list_items_hang_indent_on_wrap() {
        let doc = Document {
            blocks: vec![Block::List {
                ordered: false,
                items: vec![vec![Span::Text(
                    "Engraving with a wand of wishing or zapping it for a long wish."
                        .into(),
                )]],
            }],
        };
        let layout = layout_document(&doc, 28);
        let lines: Vec<String> = plain_rows(&layout.rows)
            .into_iter()
            .filter(|l| !l.is_empty())
            .collect();
        assert!(lines[0].starts_with("• "), "{lines:?}");
        assert!(lines.len() > 1, "expected wrap: {lines:?}");
        for cont in &lines[1..] {
            assert!(
                cont.starts_with("  ") && !cont.starts_with("• "),
                "continuation should hang under bullet text: {lines:?}"
            );
        }
    }

    #[test]
    fn alchemy_live_soft_newline_hang_from_db_shape() {
        // Real Alchemy cells start with Text("• (") then Link spans, with "\n" mid-Text.
        use crate::document::{LinkTarget, TableCell, TableRow};
        let doc = Document {
            blocks: vec![Block::Table {
                rows: vec![TableRow {
                    is_header: false,
                    cells: vec![TableCell {
                        spans: vec![
                            Span::Text("• (".into()),
                            Span::Link {
                                text: vec![Span::Text("healing".into())],
                                target: LinkTarget::Wiki {
                                    title: "potion of healing".into(),
                                    section: None,
                                },
                            },
                            Span::Text(", or full healing) + \n(".into()),
                            Span::Link {
                                text: vec![Span::Text("blindness".into())],
                                target: LinkTarget::Wiki {
                                    title: "potion of blindness".into(),
                                    section: None,
                                },
                            },
                            Span::Text(")".into()),
                        ],
                        colspan: 1,
                    }],
                }],
            }],
        };
        let layout = layout_document(&doc, 48);
        let lines = plain_rows(&layout.rows);
        let cont = lines
            .iter()
            .find(|l| l.contains("blindness"))
            .unwrap_or_else(|| panic!("missing cont: {lines:?}"));
        let cell = cont.split('│').find(|p| p.contains("blindness")).unwrap_or("");
        assert!(
            cell.starts_with("  (") || cell.starts_with("   ("),
            "expected hang under bullet text, got {cell:?} in {lines:?}"
        );
    }
}