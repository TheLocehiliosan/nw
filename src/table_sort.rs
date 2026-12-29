//! Numeric-aware transient sorting for wiki tables.

use crate::document::{Span, TableCell, TableRow};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortDir {
    Asc,
    Desc,
}

impl SortDir {
    pub fn toggle(self) -> Self {
        match self {
            SortDir::Asc => SortDir::Desc,
            SortDir::Desc => SortDir::Asc,
        }
    }

    pub fn arrow(self) -> char {
        match self {
            SortDir::Asc => '↑',
            SortDir::Desc => '↓',
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum SortValue {
    Num(f64),
    Text(String),
    Empty,
}

/// Stable-sort body rows by `col`. Header rows stay pinned at the top (in order).
pub fn sort_table_body(rows: &mut Vec<TableRow>, col: usize, dir: SortDir) {
    let mut headers = Vec::new();
    let mut body = Vec::new();
    for row in rows.drain(..) {
        if row.is_header {
            headers.push(row);
        } else {
            body.push(row);
        }
    }
    body.sort_by(|a, b| {
        let ka = sort_value_for_row(a, col);
        let kb = sort_value_for_row(b, col);
        cmp_sort_values(&ka, &kb, dir)
    });
    rows.extend(headers);
    rows.extend(body);
}

fn sort_value_for_row(row: &TableRow, col: usize) -> SortValue {
    let plain = row
        .cells
        .get(col)
        .map(cell_plain)
        .unwrap_or_default();
    parse_sort_value(&plain)
}

pub fn cell_plain(cell: &TableCell) -> String {
    let mut s = String::new();
    walk_plain(&cell.spans, &mut s);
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

fn parse_sort_value(raw: &str) -> SortValue {
    let t = raw
        .trim()
        .chars()
        .filter(|c| *c != ',')
        .collect::<String>();
    let t = t
        .trim()
        .trim_end_matches('†')
        .trim_end_matches('*')
        .trim();
    if t.is_empty()
        || t == "—"
        || t == "–"
        || t == "-"
        || t.eq_ignore_ascii_case("n/a")
    {
        return SortValue::Empty;
    }
    if let Ok(n) = t.parse::<f64>() {
        return SortValue::Num(n);
    }
    // Leading number: "12†" (dagger already stripped), "3.5%"
    let lead: String = t
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-' || *c == '+')
        .collect();
    if lead.len() > 1 || lead.chars().any(|c| c.is_ascii_digit()) {
        if let Ok(n) = lead.parse::<f64>() {
            return SortValue::Num(n);
        }
    }
    SortValue::Text(t.to_ascii_lowercase())
}

fn cmp_sort_values(a: &SortValue, b: &SortValue, dir: SortDir) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    // Blanks always sink to the bottom, regardless of direction.
    match (a, b) {
        (SortValue::Empty, SortValue::Empty) => Ordering::Equal,
        (SortValue::Empty, _) => Ordering::Greater,
        (_, SortValue::Empty) => Ordering::Less,
        (SortValue::Num(x), SortValue::Num(y)) => {
            let o = x.total_cmp(y);
            if dir == SortDir::Asc {
                o
            } else {
                o.reverse()
            }
        }
        (SortValue::Text(x), SortValue::Text(y)) => {
            let o = x.cmp(y);
            if dir == SortDir::Asc {
                o
            } else {
                o.reverse()
            }
        }
        // Numbers before text when ascending (typical for mixed columns).
        (SortValue::Num(_), SortValue::Text(_)) => {
            if dir == SortDir::Asc {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        }
        (SortValue::Text(_), SortValue::Num(_)) => {
            if dir == SortDir::Asc {
                Ordering::Greater
            } else {
                Ordering::Less
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::Span;

    fn row(is_header: bool, cells: &[&str]) -> TableRow {
        TableRow {
            is_header,
            cells: cells
                .iter()
                .map(|t| TableCell {
                    spans: vec![Span::Text((*t).into())],
                    colspan: 1,
                })
                .collect(),
        }
    }

    #[test]
    fn numeric_sort_weight_per_ac() {
        let mut rows = vec![
            row(true, &["Name", "Weight/AC"]),
            row(false, &["leather jacket", "30"]),
            row(false, &["dragon scale mail", "4.4"]),
            row(false, &["dwarvish mithril-coat", "25"]),
            row(false, &["orcish ring mail", "125"]),
        ];
        sort_table_body(&mut rows, 1, SortDir::Asc);
        let names: Vec<_> = rows
            .iter()
            .filter(|r| !r.is_header)
            .map(|r| cell_plain(&r.cells[0]))
            .collect();
        assert_eq!(
            names,
            vec![
                "dragon scale mail",
                "dwarvish mithril-coat",
                "leather jacket",
                "orcish ring mail",
            ]
        );
        sort_table_body(&mut rows, 1, SortDir::Desc);
        let names: Vec<_> = rows
            .iter()
            .filter(|r| !r.is_header)
            .map(|r| cell_plain(&r.cells[0]))
            .collect();
        assert_eq!(names[0], "orcish ring mail");
        assert_eq!(names[3], "dragon scale mail");
    }

    #[test]
    fn blanks_sink_and_headers_stay() {
        let mut rows = vec![
            row(true, &["A", "B"]),
            row(false, &["z", ""]),
            row(false, &["a", "2"]),
            row(false, &["m", "—"]),
        ];
        sort_table_body(&mut rows, 1, SortDir::Asc);
        assert!(rows[0].is_header);
        assert_eq!(cell_plain(&rows[1].cells[0]), "a");
        let blanks: Vec<_> = rows
            .iter()
            .skip(2)
            .map(|r| cell_plain(&r.cells[0]))
            .collect();
        assert_eq!(blanks.len(), 2);
        assert!(blanks.contains(&"z".into()) && blanks.contains(&"m".into()));
    }

    #[test]
    fn parse_dagger_and_decimals() {
        assert_eq!(parse_sort_value("12†"), SortValue::Num(12.0));
        assert_eq!(parse_sort_value("66.7"), SortValue::Num(66.7));
        assert_eq!(parse_sort_value("1,250"), SortValue::Num(1250.0));
    }
}
