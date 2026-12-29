use serde::{Deserialize, Serialize};

/// Terminal-oriented document produced at update time.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Document {
    pub blocks: Vec<Block>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Block {
    Heading { level: u8, spans: Vec<Span> },
    Paragraph { spans: Vec<Span> },
    /// Preformatted lines (space-indented / `<pre>`). Spans allow wiki links
    /// whose *display* labels keep ASCII-art column alignment.
    Pre { lines: Vec<Vec<Span>> },
    /// Colored tty/des-file map (from `<replacecharsblock rules="ttymap">`).
    TtyMap { rows: Vec<Vec<MapGlyph>> },
    List { ordered: bool, items: Vec<Vec<Span>> },
    /// Definition list (`;term` / `:definition`), used by `{{message}}`.
    DefList {
        items: Vec<(Vec<Span>, Vec<Span>)>,
    },
    Table { rows: Vec<TableRow> },
    /// Indented aside (e.g. upcoming / recent version notes).
    Callout {
        label: String,
        title: Vec<Span>,
        body: Vec<Span>,
    },
    Rule,
    Notice { text: String },
    Empty,
}

/// One cell of a tty map: glyph + optional wiki color name (`red`, `lightgray`, …).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MapGlyph {
    pub ch: char,
    pub color: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TableRow {
    pub cells: Vec<TableCell>,
    pub is_header: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TableCell {
    pub spans: Vec<Span>,
    pub colspan: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Span {
    Text(String),
    Bold(Vec<Span>),
    Italic(Vec<Span>),
    Code(String),
    /// Colored glyph/text from wiki color templates (`{{red|}}`, …).
    Colored {
        color: String,
        inner: Vec<Span>,
    },
    Link {
        text: Vec<Span>,
        target: LinkTarget,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum LinkTarget {
    Wiki { title: String, section: Option<String> },
    External { url: String },
}

impl Document {
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for block in &self.blocks {
            match block {
                Block::Heading { spans, .. } | Block::Paragraph { spans } => {
                    append_spans(&mut out, spans);
                    out.push('\n');
                }
                Block::Pre { lines } => {
                    for line in lines {
                        append_spans(&mut out, line);
                        out.push('\n');
                    }
                }
                Block::TtyMap { rows } => {
                    for row in rows {
                        for g in row {
                            out.push(g.ch);
                        }
                        out.push('\n');
                    }
                }
                Block::List { items, .. } => {
                    for item in items {
                        append_spans(&mut out, item);
                        out.push('\n');
                    }
                }
                Block::DefList { items } => {
                    for (term, def) in items {
                        append_spans(&mut out, term);
                        out.push('\n');
                        if !def.is_empty() {
                            out.push_str("  ");
                            append_spans(&mut out, def);
                            out.push('\n');
                        }
                    }
                }
                Block::Table { rows } => {
                    for row in rows {
                        for cell in &row.cells {
                            append_spans(&mut out, &cell.spans);
                            out.push('\t');
                        }
                        out.push('\n');
                    }
                }
                Block::Notice { text } => {
                    out.push_str(text);
                    out.push('\n');
                }
                Block::Callout { label, title, body } => {
                    out.push_str("  ┌─ ");
                    out.push_str(label);
                    if !title.is_empty() {
                        out.push_str(": ");
                        append_spans(&mut out, title);
                    }
                    out.push_str(" ─\n");
                    if !body.is_empty() {
                        let mut body_text = String::new();
                        append_spans(&mut body_text, body);
                        for line in body_text.split('\n') {
                            out.push_str("  │ ");
                            out.push_str(line);
                            out.push('\n');
                        }
                    }
                    out.push_str("  └─\n");
                }
                Block::Rule | Block::Empty => out.push('\n'),
            }
        }
        out
    }

}

fn append_spans(out: &mut String, spans: &[Span]) {
    for span in spans {
        match span {
            Span::Text(t) | Span::Code(t) => out.push_str(t),
            Span::Bold(inner) | Span::Italic(inner) | Span::Colored { inner, .. } => {
                append_spans(out, inner)
            }
            Span::Link { text, .. } => append_spans(out, text),
        }
    }
}
