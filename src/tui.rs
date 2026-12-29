use crate::db::{wiki_url, Db, PageRow, SearchHit};
use crate::document::{Document, LinkTarget};
use crate::layout::{
    layout_document, layout_document_with, HeadingHit, Layout, TableHit, TableLayoutFocus,
};
use crate::paths::db_path;
use crate::table_sort::{sort_table_body, SortDir};
use anyhow::{bail, Result};
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use ratatui::layout::{Constraint, Layout as TuiLayout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span as TuiSpan};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph};
use ratatui::{DefaultTerminal, Frame};
use std::io;
use std::path::PathBuf;

pub struct ReaderOptions {
    pub data_dir: Option<PathBuf>,
    pub initial_title: Option<String>,
    pub print_only: bool,
}

pub fn run_reader(opts: ReaderOptions) -> Result<()> {
    let path = db_path(opts.data_dir.as_ref());
    // Ensure FTS exists for DBs built before schema v2 (needs a write).
    {
        let db = Db::open_readwrite(&path)?;
        db.ensure_fts()?;
    }
    let db = Db::open_readonly(&path)?;

    if opts.print_only {
        let title = opts
            .initial_title
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("print requires a page title"))?;
        let (page, from) = db.resolve_page(title)?;
        print_page(&page, from.as_deref())?;
        return Ok(());
    }

    let titles = db.browsable_titles()?;
    let mut app = App::new(db, titles);

    if let Some(title) = opts.initial_title {
        app.open_title(&title)?;
    } else {
        app.mode = Mode::Fuzzy;
    }

    let mut terminal = setup_terminal()?;
    let result = run_loop(&mut terminal, &mut app);
    restore_terminal(&mut terminal)?;
    result
}

fn print_page(page: &PageRow, redirected_from: Option<&str>) -> Result<()> {
    if let Some(from) = redirected_from {
        println!("(Redirected from {from})\n");
    }
    println!("{}\n{}", page.title, "─".repeat(page.title.len().max(8)));
    if let Some(json) = &page.body_json {
        let doc: Document = serde_json::from_str(json)?;
        print!("{}", doc.plain_text());
    } else if let Some(plain) = &page.plain_text {
        print!("{plain}");
    } else if let Some(raw) = &page.raw_text {
        print!("{raw}");
    }
    Ok(())
}

fn setup_terminal() -> Result<DefaultTerminal> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let terminal = ratatui::init();
    Ok(terminal)
}

fn restore_terminal(terminal: &mut DefaultTerminal) -> Result<()> {
    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
    ratatui::restore();
    Ok(())
}

#[derive(Clone)]
struct HistoryEntry {
    title: String,
    scroll_y: usize,
    scroll_x: usize,
    selected_link: Option<usize>,
}

enum Mode {
    Read,
    Fuzzy,
    Find,
    Search,
    Outline,
    Help,
}

struct App {
    db: Db,
    titles: Vec<String>,
    mode: Mode,
    page: Option<PageRow>,
    redirected_from: Option<String>,
    doc: Document,
    layout: Layout,
    scroll_y: usize,
    scroll_x: usize,
    selected_link: Option<usize>,
    history: Vec<HistoryEntry>,
    fuzzy_query: String,
    fuzzy_results: Vec<String>,
    fuzzy_state: ListState,
    search_query: String,
    search_results: Vec<SearchHit>,
    search_state: ListState,
    outline_query: String,
    /// Indices into `layout.headings` for the current outline filter.
    outline_results: Vec<usize>,
    outline_state: ListState,
    find_query: String,
    /// In-page find hits: (layout row, start cell idx, end cell idx exclusive).
    find_matches: Vec<(usize, usize, usize)>,
    find_idx: usize,
    status: String,
    pending_g: bool,
    wrap_width: usize,
    view_h: usize,
    view_w: usize,
    /// Content pane rect from the last draw (for mouse hit-testing).
    body_area: Rect,
    /// Transient table column focus + sort (does not mutate stored page JSON).
    table_ui: Option<TableUi>,
    /// Scroll offset inside the help popup (lines).
    help_scroll: usize,
    /// Visible help text rows from the last draw (for clamping scroll).
    help_view_h: usize,
    /// Whether help content exceeds the popup (status / key hints).
    help_scrollable: bool,
    /// Session toggle: subtle background on alternate table body rows.
    zebra_tables: bool,
}

/// Column-focus sort UI for one table on the current page.
struct TableUi {
    table_idx: usize,
    block_idx: usize,
    focus_col: usize,
    /// Active sort, if any (column + direction).
    sort: Option<(usize, SortDir)>,
}

impl App {
    fn new(db: Db, titles: Vec<String>) -> Self {
        Self {
            db,
            titles,
            mode: Mode::Read,
            page: None,
            redirected_from: None,
            doc: Document::default(),
            layout: Layout {
                rows: Vec::new(),
                links: Vec::new(),
                headings: Vec::new(),
                tables: Vec::new(),
                width: 80,
            },
            scroll_y: 0,
            scroll_x: 0,
            selected_link: None,
            history: Vec::new(),
            fuzzy_query: String::new(),
            fuzzy_results: Vec::new(),
            fuzzy_state: ListState::default(),
            search_query: String::new(),
            search_results: Vec::new(),
            search_state: ListState::default(),
            outline_query: String::new(),
            outline_results: Vec::new(),
            outline_state: ListState::default(),
            find_query: String::new(),
            find_matches: Vec::new(),
            find_idx: 0,
            status: String::new(),
            pending_g: false,
            wrap_width: 80,
            view_h: 20,
            view_w: 80,
            body_area: Rect::default(),
            table_ui: None,
            help_scroll: 0,
            help_view_h: 1,
            help_scrollable: false,
            zebra_tables: false,
        }
    }

    fn open_help(&mut self) {
        self.mode = Mode::Help;
        self.help_scroll = 0;
        self.help_scrollable = false;
    }

    fn close_help(&mut self) {
        self.mode = Mode::Read;
        self.help_scroll = 0;
    }

    fn scroll_help(&mut self, delta: isize) {
        let max = help_text()
            .lines()
            .count()
            .saturating_sub(self.help_view_h.max(1));
        let next = (self.help_scroll as isize + delta).clamp(0, max as isize) as usize;
        self.help_scroll = next;
    }

    fn open_outline(&mut self) {
        if self.layout.headings.is_empty() {
            self.status = "No headings on this page".into();
            return;
        }
        self.outline_query.clear();
        self.update_outline(true);
        self.mode = Mode::Outline;
    }

    fn update_outline(&mut self, prefer_viewport: bool) {
        let headings = &self.layout.headings;
        if headings.is_empty() {
            self.outline_results.clear();
            self.outline_state.select(None);
            return;
        }

        if self.outline_query.is_empty() {
            self.outline_results = (0..headings.len()).collect();
        } else {
            let titles: Vec<String> = headings.iter().map(|h| h.title.clone()).collect();
            let matched = fuzzy_filter(&titles, &self.outline_query, titles.len());
            let mut used = vec![false; headings.len()];
            self.outline_results.clear();
            for title in matched {
                if let Some((idx, _)) = headings
                    .iter()
                    .enumerate()
                    .find(|(i, h)| !used[*i] && h.title == title)
                {
                    used[idx] = true;
                    self.outline_results.push(idx);
                }
            }
        }

        if self.outline_results.is_empty() {
            self.outline_state.select(None);
            return;
        }

        if prefer_viewport && self.outline_query.is_empty() {
            // Prefer the heading for the current viewport.
            let mut best = 0usize;
            for (pos, &hi) in self.outline_results.iter().enumerate() {
                if headings[hi].row <= self.scroll_y {
                    best = pos;
                } else {
                    break;
                }
            }
            self.outline_state.select(Some(best));
        } else {
            self.outline_state.select(Some(0));
        }
    }

    fn jump_to_outline_selection(&mut self) {
        let Some(sel) = self.outline_state.selected() else {
            return;
        };
        let Some(&heading_idx) = self.outline_results.get(sel) else {
            return;
        };
        let Some(heading) = self.layout.headings.get(heading_idx).cloned() else {
            return;
        };
        self.scroll_y = heading.row;
        self.scroll_x = 0;
        self.outline_query.clear();
        self.mode = Mode::Read;
        self.status = format!("→ {}", heading.title);
    }

    /// Open a page from navigation (fuzzy / search / link). Missing targets are
    /// reported in the status line — they must not tear down the TUI.
    fn open_title(&mut self, title: &str) -> Result<()> {
        match self.db.resolve_page(title) {
            Ok((page, from)) => {
                if self.page.is_some() {
                    self.push_history();
                }
                self.load_page(page, from, true)?;
                self.mode = Mode::Read;
            }
            Err(err) => {
                self.status = err.to_string();
                // Leave overlays so the status line is visible when we have a page.
                if self.page.is_some() {
                    self.mode = Mode::Read;
                }
            }
        }
        Ok(())
    }

    fn load_page(
        &mut self,
        page: PageRow,
        from: Option<String>,
        reset_scroll: bool,
    ) -> Result<()> {
        let doc = if let Some(json) = &page.body_json {
            serde_json::from_str(json)?
        } else {
            Document {
                blocks: vec![crate::document::Block::Notice {
                    text: "No pre-rendered body for this page.".into(),
                }],
            }
        };
        self.doc = doc;
        self.table_ui = None;
        self.relayout();
        self.page = Some(page);
        self.redirected_from = from;
        if reset_scroll {
            self.scroll_y = 0;
            self.scroll_x = 0;
            self.selected_link = if self.layout.links.is_empty() {
                None
            } else {
                Some(0)
            };
        }
        self.find_matches.clear();
        self.status.clear();
        Ok(())
    }

    fn relayout(&mut self) {
        let mut doc = self.doc.clone();
        if let Some(ui) = &self.table_ui {
            if let Some((col, dir)) = ui.sort {
                if let Some(crate::document::Block::Table { rows }) =
                    doc.blocks.get_mut(ui.block_idx)
                {
                    sort_table_body(rows, col, dir);
                }
            }
        }
        self.layout = match self.table_layout_focus() {
            Some(focus) => layout_document_with(&doc, self.wrap_width, Some(focus)),
            None => layout_document(&doc, self.wrap_width),
        };
        if let Some(sel) = self.selected_link {
            if sel >= self.layout.links.len() {
                self.selected_link = if self.layout.links.is_empty() {
                    None
                } else {
                    Some(0)
                };
            }
        }
        // Keep find highlights in sync after table reorder.
        if !self.find_query.is_empty() {
            self.find_matches = collect_find_matches(&self.layout.rows, &self.find_query);
            if self.find_idx >= self.find_matches.len() {
                self.find_idx = 0;
            }
        }
    }

    fn table_layout_focus(&self) -> Option<TableLayoutFocus> {
        let ui = self.table_ui.as_ref()?;
        Some(TableLayoutFocus {
            table_idx: ui.table_idx,
            focus_col: ui.focus_col,
            sort_col: ui.sort.map(|(c, _)| c),
            ascending: ui
                .sort
                .map(|(_, d)| d == SortDir::Asc)
                .unwrap_or(true),
        })
    }

    fn clear_table_ui(&mut self) {
        if self.table_ui.is_some() {
            self.table_ui = None;
            self.relayout();
            self.status.clear();
        }
    }

    fn focus_viewport_table(&mut self) {
        let Some(hit) = table_under_viewport(self) else {
            self.status = "No table in view".into();
            return;
        };
        let ncols = hit.ncols.max(1);
        let prev = self.table_ui.as_ref();
        let same = prev.is_some_and(|u| u.table_idx == hit.table_idx);
        let focus_col = if same {
            prev.map(|u| u.focus_col.min(ncols - 1)).unwrap_or(0)
        } else {
            0
        };
        let sort = if same {
            prev.and_then(|u| u.sort)
        } else {
            None
        };
        self.table_ui = Some(TableUi {
            table_idx: hit.table_idx,
            block_idx: hit.block_idx,
            focus_col,
            sort,
        });
        self.relayout();
        self.status = table_ui_status(self);
    }

    fn cycle_table_column(&mut self, dir: isize) {
        if self.table_ui.is_none() {
            self.focus_viewport_table();
            if self.table_ui.is_none() {
                return;
            }
        }
        let Some(hit) = self
            .table_ui
            .as_ref()
            .and_then(|u| self.layout.tables.get(u.table_idx).cloned())
        else {
            self.table_ui = None;
            return;
        };
        let ncols = hit.ncols.max(1);
        let ui = self.table_ui.as_mut().unwrap();
        let n = ncols as isize;
        ui.focus_col = (ui.focus_col as isize + dir).rem_euclid(n) as usize;
        self.relayout();
        self.status = table_ui_status(self);
    }

    fn toggle_table_sort(&mut self) {
        if self.table_ui.is_none() {
            self.focus_viewport_table();
            if self.table_ui.is_none() {
                return;
            }
        }
        let ui = self.table_ui.as_mut().unwrap();
        let col = ui.focus_col;
        ui.sort = match ui.sort {
            Some((c, dir)) if c == col => Some((col, dir.toggle())),
            _ => Some((col, SortDir::Asc)),
        };
        self.relayout();
        self.status = table_ui_status(self);
    }

    fn push_history(&mut self) {
        if let Some(page) = &self.page {
            self.history.push(HistoryEntry {
                title: page.title.clone(),
                scroll_y: self.scroll_y,
                scroll_x: self.scroll_x,
                selected_link: self.selected_link,
            });
        }
    }

    fn go_back(&mut self) -> Result<()> {
        let Some(entry) = self.history.pop() else {
            self.status = "No previous page".into();
            return Ok(());
        };
        match self.db.resolve_page(&entry.title) {
            Ok((page, from)) => {
                self.load_page(page, from, false)?;
                self.scroll_y = entry.scroll_y;
                self.scroll_x = entry.scroll_x;
                self.selected_link = entry.selected_link;
            }
            Err(err) => {
                // Put the entry back so Backspace can be retried / history stays sane.
                self.history.push(entry);
                self.status = err.to_string();
            }
        }
        Ok(())
    }

    fn follow_selected_link(&mut self) -> Result<()> {
        let Some(idx) = self.selected_link else {
            return Ok(());
        };
        let Some(link) = self.layout.links.get(idx).cloned() else {
            return Ok(());
        };
        match link.target {
            LinkTarget::Wiki { title, .. } => {
                self.open_title(&title)?;
            }
            LinkTarget::External { url } => {
                let _ = open::that(&url);
                self.status = format!("Opened {url}");
            }
        }
        Ok(())
    }

    fn open_in_browser(&mut self) {
        if let Some(page) = &self.page {
            let url = wiki_url(&page.title);
            let _ = open::that(&url);
            self.status = format!("Opened {url}");
        }
    }

    fn update_fuzzy(&mut self) {
        self.fuzzy_results = fuzzy_filter(&self.titles, &self.fuzzy_query, 50);
        if self.fuzzy_results.is_empty() {
            self.fuzzy_state.select(None);
        } else {
            self.fuzzy_state.select(Some(0));
        }
        // Clear a prior open-failure message once the user edits the query.
        if self.page.is_none() {
            self.status.clear();
        }
    }

    fn update_search(&mut self) {
        match self.db.search_fulltext(&self.search_query, 50) {
            Ok(hits) => {
                self.search_results = hits;
                if self.search_results.is_empty() {
                    self.search_state.select(None);
                } else {
                    self.search_state.select(Some(0));
                }
            }
            Err(err) => {
                self.search_results.clear();
                self.search_state.select(None);
                self.status = format!("Search error: {err}");
            }
        }
    }

    fn open_search_selection(&mut self) -> Result<()> {
        let Some(i) = self.search_state.selected() else {
            return Ok(());
        };
        let Some(hit) = self.search_results.get(i).cloned() else {
            return Ok(());
        };
        let query = self.search_query.clone();
        self.open_title(&hit.title)?;
        // Jump to the first on-page occurrence of the search text (only if open worked).
        if self.page.as_ref().is_some_and(|p| {
            p.title.eq_ignore_ascii_case(&hit.title)
                || self
                    .redirected_from
                    .as_ref()
                    .is_some_and(|f| f.eq_ignore_ascii_case(&hit.title))
        }) && !query.is_empty()
        {
            self.find_query = query;
            self.run_find();
        }
        Ok(())
    }

    fn run_find(&mut self) {
        self.find_matches = collect_find_matches(&self.layout.rows, &self.find_query);
        self.find_idx = 0;
        if !self.find_matches.is_empty() {
            // Start from the current viewport, not always match 0.
            self.next_find_from_position(false, /*wrap_from_nav=*/ true);
        } else {
            self.status = "No matches".into();
        }
    }

    fn jump_to_find(&mut self, idx: usize) {
        if self.find_matches.is_empty() {
            return;
        }
        self.find_idx = idx % self.find_matches.len();
        let (y, _, _) = self.find_matches[self.find_idx];
        self.scroll_y = y.saturating_sub(2);
        // Match count is composed into the status line at draw time.
        if self.status == "No matches"
            || self.status.starts_with("Match ")
        {
            self.status.clear();
        }
    }

    /// If `(row, cell)` lies in a find hit, returns whether that hit is current.
    fn find_hit_at(&self, row: usize, cell_idx: usize) -> Option<bool> {
        for (i, &(ry, start, end)) in self.find_matches.iter().enumerate() {
            if ry == row && cell_idx >= start && cell_idx < end {
                return Some(i == self.find_idx);
            }
        }
        None
    }

    fn next_find(&mut self, reverse: bool) {
        self.next_find_from_position(reverse, /*wrap_from_nav=*/ true);
    }

    /// Move to the next/previous find hit relative to where the reader is now.
    ///
    /// If the current hit is still on screen, continue after/before it.
    /// Otherwise start from the viewport (where the user navigated to).
    fn next_find_from_position(&mut self, reverse: bool, wrap: bool) {
        if self.find_matches.is_empty() {
            return;
        }
        let view_h = self.view_h.max(1);
        let (anchor_row, anchor_cell, skip_current) =
            self.find_navigation_anchor(view_h, reverse);
        let skip = if skip_current {
            Some(self.find_idx)
        } else {
            None
        };
        let Some(idx) = pick_find_index(
            &self.find_matches,
            anchor_row,
            anchor_cell,
            reverse,
            wrap,
            skip,
        ) else {
            return;
        };
        self.jump_to_find(idx);
    }

    /// Anchor for n/N: current hit if visible, else the viewport edge.
    fn find_navigation_anchor(&self, view_h: usize, reverse: bool) -> (usize, usize, bool) {
        let y0 = self.scroll_y;
        let y1 = y0.saturating_add(view_h);
        if let Some(&(row, start, end)) = self.find_matches.get(self.find_idx) {
            if row >= y0 && row < y1 {
                // Continue from the current hit (after it forward, before it back).
                return if reverse {
                    (row, start, true)
                } else {
                    (row, end, true)
                };
            }
        }
        // User navigated elsewhere — search from the viewport.
        if reverse {
            (y1.saturating_sub(1), usize::MAX, false)
        } else {
            (y0, 0, false)
        }
    }

    fn scroll_by(&mut self, dy: isize, view_h: usize) {
        self.clear_flash_status();
        let max_y = self.layout.height().saturating_sub(view_h.max(1));
        let next = self.scroll_y as isize + dy;
        self.scroll_y = next.clamp(0, max_y as isize) as usize;
    }

    fn scroll_x_by(&mut self, dx: isize, view_w: usize) {
        self.clear_flash_status();
        let max_x = self
            .layout
            .max_row_width()
            .saturating_sub(view_w.max(1));
        let next = self.scroll_x as isize + dx;
        self.scroll_x = next.clamp(0, max_x as isize) as usize;
    }

    /// Drop short-lived status tips (e.g. zebra on/off) on the next action.
    fn clear_flash_status(&mut self) {
        if self.status == "zebra on" || self.status == "zebra off" {
            self.status.clear();
        }
    }
}

fn fuzzy_filter(titles: &[String], query: &str, limit: usize) -> Vec<String> {
    if query.is_empty() {
        return titles.iter().take(limit).cloned().collect();
    }
    // nucleo lowercases the haystack when ignore_case is on, but compares the
    // needle verbatim. An uppercase needle can pass the ASCII prefilter and
    // then panic in fuzzy_optimal ("should have been caught by prefilter").
    let query = query.to_lowercase();
    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut buf = Vec::new();
    let mut scored: Vec<(i32, &String)> = Vec::new();
    let mut qbuf = Vec::new();
    let q = Utf32Str::new(&query, &mut qbuf);
    for title in titles {
        buf.clear();
        let hay = Utf32Str::new(title, &mut buf);
        if let Some(score) = matcher.fuzzy_match(hay, q) {
            scored.push((score as i32, title));
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.len().cmp(&b.1.len())));
    scored
        .into_iter()
        .take(limit)
        .map(|(_, t)| t.clone())
        .collect()
}

fn run_loop(terminal: &mut DefaultTerminal, app: &mut App) -> Result<()> {
    loop {
        terminal.draw(|f| draw(f, app))?;
        let quit = match event::read()? {
            Event::Key(key) if key.kind == KeyEventKind::Press => handle_key(app, key)?,
            Event::Mouse(mouse) => handle_mouse(app, mouse)?,
            _ => false,
        };
        if quit {
            break;
        }
    }
    Ok(())
}

/// Returns true if the app should quit.
fn handle_mouse(app: &mut App, mouse: MouseEvent) -> Result<bool> {
    match app.mode {
        Mode::Help => {
            match mouse.kind {
                MouseEventKind::ScrollUp => app.scroll_help(-3),
                MouseEventKind::ScrollDown => app.scroll_help(3),
                MouseEventKind::Down(_) => app.close_help(),
                _ => {}
            }
            return Ok(false);
        }
        Mode::Outline => {
            match mouse.kind {
                MouseEventKind::ScrollUp => outline_move(app, -1),
                MouseEventKind::ScrollDown => outline_move(app, 1),
                MouseEventKind::Down(MouseButton::Left) => app.jump_to_outline_selection(),
                _ => {}
            }
            return Ok(false);
        }
        Mode::Fuzzy | Mode::Find | Mode::Search => return Ok(false),
        Mode::Read => {}
    }

    match mouse.kind {
        MouseEventKind::ScrollUp => {
            let h = app.view_h.max(1);
            app.scroll_by(-3, h);
        }
        MouseEventKind::ScrollDown => {
            let h = app.view_h.max(1);
            app.scroll_by(3, h);
        }
        MouseEventKind::ScrollLeft => {
            let w = app.view_w.max(1);
            app.scroll_x_by(-4, w);
        }
        MouseEventKind::ScrollRight => {
            let w = app.view_w.max(1);
            app.scroll_x_by(4, w);
        }
        MouseEventKind::Down(MouseButton::Left) => {
            app.clear_flash_status();
            let Some((row, col)) = body_relative(app, mouse.column, mouse.row) else {
                return Ok(false);
            };
            match link_at_viewport(&app.layout, app.scroll_y, app.scroll_x, row, col) {
                Some(idx) if app.selected_link == Some(idx) => {
                    // Second click on the same link follows it.
                    app.follow_selected_link()?;
                }
                Some(idx) => {
                    app.selected_link = Some(idx);
                    set_link_status(app);
                }
                None => {
                    app.selected_link = None;
                    set_link_status(app);
                }
            }
        }
        _ => {}
    }
    Ok(false)
}

fn body_relative(app: &App, column: u16, row: u16) -> Option<(usize, usize)> {
    let area = app.body_area;
    if area.width == 0 || area.height == 0 {
        return None;
    }
    if column < area.x
        || row < area.y
        || column >= area.x.saturating_add(area.width)
        || row >= area.y.saturating_add(area.height)
    {
        return None;
    }
    Some((
        (row - area.y) as usize,
        (column - area.x) as usize,
    ))
}

/// Hit-test a viewport cell against laid-out link cells.
fn link_at_viewport(
    layout: &Layout,
    scroll_y: usize,
    scroll_x: usize,
    view_row: usize,
    view_col: usize,
) -> Option<usize> {
    let yi = scroll_y.saturating_add(view_row);
    let row = layout.rows.get(yi)?;
    let target_x = scroll_x.saturating_add(view_col);
    let mut col = 0usize;
    for cell in row {
        let w = unicode_width::UnicodeWidthChar::width(cell.ch).unwrap_or(0);
        if w == 0 {
            continue;
        }
        if target_x >= col && target_x < col + w {
            return cell.link_idx;
        }
        col += w;
        if col > target_x {
            break;
        }
    }
    None
}

/// Returns true if the app should quit.
fn handle_key(app: &mut App, key: KeyEvent) -> Result<bool> {
    match app.mode {
        Mode::Help => return handle_help(app, key),
        Mode::Fuzzy => return handle_fuzzy(app, key),
        Mode::Find => return handle_find_input(app, key),
        Mode::Search => return handle_search(app, key),
        Mode::Outline => return handle_outline(app, key),
        Mode::Read => {}
    }

    // Flash tips clear on the next key (except re-toggling Z, which replaces them).
    if key.code != KeyCode::Char('Z') {
        app.clear_flash_status();
    }

    if app.pending_g {
        app.pending_g = false;
        if key.code == KeyCode::Char('g') {
            app.scroll_y = 0;
            return Ok(false);
        }
    }

    match key.code {
        KeyCode::Char('q') => return Ok(true),
        KeyCode::Esc => {
            app.clear_table_ui();
        }
        KeyCode::Char('?') => app.open_help(),
        KeyCode::Char('f') => {
            app.mode = Mode::Fuzzy;
            app.fuzzy_query.clear();
            app.update_fuzzy();
        }
        KeyCode::Char('S') => {
            app.focus_viewport_table();
        }
        KeyCode::Char('Z') => {
            app.zebra_tables = !app.zebra_tables;
            app.status = if app.zebra_tables {
                "zebra on".into()
            } else {
                "zebra off".into()
            };
        }
        KeyCode::Char('s') => {
            if app.table_ui.is_some() {
                app.toggle_table_sort();
            } else {
                app.mode = Mode::Search;
                app.search_query.clear();
                app.search_results.clear();
                app.search_state.select(None);
                app.status.clear();
            }
        }
        KeyCode::Char('t') => app.open_outline(),
        KeyCode::Char('/') => {
            app.mode = Mode::Find;
            app.find_query.clear();
            app.find_matches.clear();
            app.find_idx = 0;
        }
        KeyCode::Char('n') => app.next_find(false),
        KeyCode::Char('N') => app.next_find(true),
        KeyCode::Char('o') => app.open_in_browser(),
        KeyCode::Char('b') | KeyCode::Backspace => app.go_back()?,
        KeyCode::Tab => {
            if app.table_ui.is_some() {
                app.cycle_table_column(1);
            } else {
                cycle_visible_link(app, 1);
            }
        }
        KeyCode::BackTab => {
            if app.table_ui.is_some() {
                app.cycle_table_column(-1);
            } else {
                cycle_visible_link(app, -1);
            }
        }
        KeyCode::Enter => {
            if app.table_ui.is_some() {
                app.toggle_table_sort();
            } else {
                app.follow_selected_link()?;
            }
        }
        KeyCode::Char('j') | KeyCode::Down => {
            let h = app.view_h.max(1);
            app.scroll_by(1, h);
        }
        KeyCode::Char('k') | KeyCode::Up => {
            let h = app.view_h.max(1);
            app.scroll_by(-1, h);
        }
        KeyCode::Char('h') | KeyCode::Left => {
            let w = app.view_w.max(1);
            app.scroll_x_by(-4, w);
        }
        KeyCode::Char('l') | KeyCode::Right => {
            let w = app.view_w.max(1);
            app.scroll_x_by(4, w);
        }
        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            let h = app.view_h.max(1);
            app.scroll_by(-(h as isize / 2).max(1), h);
        }
        KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            let h = app.view_h.max(1);
            app.scroll_by((h as isize / 2).max(1), h);
        }
        KeyCode::PageDown | KeyCode::Char(' ') => {
            let h = app.view_h.max(1);
            app.scroll_by(h as isize, h);
        }
        KeyCode::PageUp => {
            let h = app.view_h.max(1);
            app.scroll_by(-(h as isize), h);
        }
        KeyCode::Home => app.scroll_y = 0,
        KeyCode::End | KeyCode::Char('G') => {
            // Pin the last line to the bottom of the viewport (not the top —
            // height-1 as scroll_y leaves the rest of the screen blank).
            let h = app.view_h.max(1);
            app.scroll_y = app.layout.height().saturating_sub(h);
        }
        KeyCode::Char('g') => app.pending_g = true,
        _ => {}
    }
    Ok(false)
}

/// Link target for the status line (composed with find info at draw time).
fn selected_link_status(app: &App) -> Option<String> {
    let idx = app.selected_link?;
    let link = app.layout.links.get(idx)?;
    Some(match &link.target {
        LinkTarget::Wiki { title, section } => {
            if let Some(sec) = section {
                format!("→ {title}#{sec}")
            } else {
                format!("→ {title}")
            }
        }
        LinkTarget::External { url } => format!("↗ {url}"),
    })
}

fn set_link_status(app: &mut App) {
    // Link text is rendered from `selected_link` in draw_ui so it can sit
    // beside in-page find "Match x of y" without overwriting it.
    if app.selected_link.is_none()
        && (app.status.starts_with('→') || app.status.starts_with('↗'))
    {
        app.status.clear();
    }
}

/// Link indices that have at least one cell inside the current viewport.
fn visible_link_indices(app: &App) -> Vec<usize> {
    let y0 = app.scroll_y;
    let y1 = y0.saturating_add(app.view_h.max(1));
    let x0 = app.scroll_x;
    let x1 = x0.saturating_add(app.view_w.max(1));
    let mut seen = Vec::new();
    for row in app.layout.rows.iter().take(y1).skip(y0) {
        let mut col = 0usize;
        for cell in row {
            let w = unicode_width::UnicodeWidthChar::width(cell.ch).unwrap_or(0);
            let cell_x0 = col;
            let cell_x1 = col + w;
            col = cell_x1;
            if cell_x1 <= x0 || cell_x0 >= x1 {
                continue;
            }
            if let Some(idx) = cell.link_idx {
                if !seen.contains(&idx) {
                    seen.push(idx);
                }
            }
        }
    }
    seen
}

/// Keep an existing selection on screen; clear it when it scrolls away.
/// Does not invent a selection when none is set (so click-to-deselect sticks).
fn sync_selected_link_to_viewport(app: &mut App) {
    let Some(current) = app.selected_link else {
        return;
    };
    let visible = visible_link_indices(app);
    if visible.contains(&current) {
        return;
    }
    app.selected_link = visible.first().copied();
    set_link_status(app);
}

fn cycle_visible_link(app: &mut App, dir: isize) {
    let visible = visible_link_indices(app);
    if visible.is_empty() {
        app.selected_link = None;
        set_link_status(app);
        return;
    }
    let next = match app.selected_link.and_then(|cur| visible.iter().position(|&i| i == cur)) {
        Some(pos) => {
            let n = visible.len() as isize;
            let idx = (pos as isize + dir).rem_euclid(n) as usize;
            visible[idx]
        }
        None => {
            if dir >= 0 {
                visible[0]
            } else {
                visible[visible.len() - 1]
            }
        }
    };
    app.selected_link = Some(next);
    set_link_status(app);
}

/// Prefer the table that overlaps the viewport most; ties → uppermost.
fn table_under_viewport(app: &App) -> Option<TableHit> {
    let y0 = app.scroll_y;
    let y1 = y0.saturating_add(app.view_h.max(1));
    let mut best: Option<(usize, TableHit)> = None;
    for hit in &app.layout.tables {
        let overlap_lo = hit.start_row.max(y0);
        let overlap_hi = hit.end_row.min(y1);
        if overlap_hi <= overlap_lo {
            continue;
        }
        let overlap = overlap_hi - overlap_lo;
        let replace = match &best {
            None => true,
            Some((best_ov, best_hit)) => {
                overlap > *best_ov
                    || (overlap == *best_ov && hit.start_row < best_hit.start_row)
            }
        };
        if replace {
            best = Some((overlap, hit.clone()));
        }
    }
    best.map(|(_, h)| h)
}

fn table_ui_status(app: &App) -> String {
    let Some(ui) = &app.table_ui else {
        return String::new();
    };
    let hit = app.layout.tables.get(ui.table_idx);
    let label = hit
        .and_then(|h| h.headers.get(ui.focus_col))
        .map(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("col {}", ui.focus_col + 1));
    match ui.sort {
        Some((col, dir)) if col == ui.focus_col => {
            format!("table {label} {} · Tab cols · Enter sort · Esc clear", dir.arrow())
        }
        Some((col, dir)) => {
            let sorted = hit
                .and_then(|h| h.headers.get(col))
                .map(|s| s.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("col {}", col + 1));
            format!(
                "table {label} · sorted {sorted} {} · Enter sort · Esc clear",
                dir.arrow()
            )
        }
        None => format!("table {label} · Tab cols · Enter sort · Esc clear"),
    }
}

fn handle_fuzzy(app: &mut App, key: KeyEvent) -> Result<bool> {
    match key.code {
        KeyCode::Esc => {
            if app.page.is_none() {
                return Ok(true);
            }
            app.mode = Mode::Read;
        }
        KeyCode::Enter => {
            if let Some(i) = app.fuzzy_state.selected() {
                if let Some(title) = app.fuzzy_results.get(i).cloned() {
                    app.open_title(&title)?;
                }
            }
        }
        KeyCode::Down
        | KeyCode::Char('n')
        | KeyCode::Char('j')
            if key.modifiers.contains(KeyModifiers::CONTROL) =>
        {
            let len = app.fuzzy_results.len();
            if len > 0 {
                let i = app.fuzzy_state.selected().unwrap_or(0);
                app.fuzzy_state.select(Some((i + 1) % len));
            }
        }
        KeyCode::Up
        | KeyCode::Char('p')
        | KeyCode::Char('k')
            if key.modifiers.contains(KeyModifiers::CONTROL) =>
        {
            let len = app.fuzzy_results.len();
            if len > 0 {
                let i = app.fuzzy_state.selected().unwrap_or(0);
                app.fuzzy_state.select(Some((i + len - 1) % len));
            }
        }
        KeyCode::Down => {
            let len = app.fuzzy_results.len();
            if len > 0 {
                let i = app.fuzzy_state.selected().unwrap_or(0);
                app.fuzzy_state.select(Some((i + 1).min(len - 1)));
            }
        }
        KeyCode::Up => {
            let len = app.fuzzy_results.len();
            if len > 0 {
                let i = app.fuzzy_state.selected().unwrap_or(0);
                app.fuzzy_state.select(Some(i.saturating_sub(1)));
            }
        }
        KeyCode::Backspace => {
            app.fuzzy_query.pop();
            app.update_fuzzy();
        }
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.fuzzy_query.push(c);
            app.update_fuzzy();
        }
        _ => {}
    }
    Ok(false)
}

fn handle_find_input(app: &mut App, key: KeyEvent) -> Result<bool> {
    match key.code {
        KeyCode::Esc => {
            app.mode = Mode::Read;
            app.find_query.clear();
            app.find_matches.clear();
            app.find_idx = 0;
            app.status.clear();
        }
        KeyCode::Enter => {
            app.run_find();
            app.mode = Mode::Read;
        }
        KeyCode::Backspace => {
            app.find_query.pop();
        }
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.find_query.push(c);
        }
        _ => {}
    }
    Ok(false)
}

fn handle_search(app: &mut App, key: KeyEvent) -> Result<bool> {
    match key.code {
        KeyCode::Esc => {
            if app.page.is_none() {
                return Ok(true);
            }
            app.mode = Mode::Read;
        }
        KeyCode::Enter => {
            app.open_search_selection()?;
        }
        KeyCode::Down
        | KeyCode::Char('n')
        | KeyCode::Char('j')
            if key.modifiers.contains(KeyModifiers::CONTROL) =>
        {
            let len = app.search_results.len();
            if len > 0 {
                let i = app.search_state.selected().unwrap_or(0);
                app.search_state.select(Some((i + 1) % len));
            }
        }
        KeyCode::Up
        | KeyCode::Char('p')
        | KeyCode::Char('k')
            if key.modifiers.contains(KeyModifiers::CONTROL) =>
        {
            let len = app.search_results.len();
            if len > 0 {
                let i = app.search_state.selected().unwrap_or(0);
                app.search_state.select(Some((i + len - 1) % len));
            }
        }
        KeyCode::Down => {
            let len = app.search_results.len();
            if len > 0 {
                let i = app.search_state.selected().unwrap_or(0);
                app.search_state.select(Some((i + 1).min(len - 1)));
            }
        }
        KeyCode::Up => {
            let len = app.search_results.len();
            if len > 0 {
                let i = app.search_state.selected().unwrap_or(0);
                app.search_state.select(Some(i.saturating_sub(1)));
            }
        }
        KeyCode::Backspace => {
            app.search_query.pop();
            app.update_search();
        }
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.search_query.push(c);
            app.update_search();
        }
        _ => {}
    }
    Ok(false)
}

fn outline_page_step(app: &App) -> isize {
    (app.view_h / 2).max(5) as isize
}

fn outline_move(app: &mut App, delta: isize) {
    let len = app.outline_results.len();
    if len == 0 {
        return;
    }
    let cur = app.outline_state.selected().unwrap_or(0) as isize;
    let next = (cur + delta).clamp(0, len as isize - 1) as usize;
    app.outline_state.select(Some(next));
}

fn handle_outline(app: &mut App, key: KeyEvent) -> Result<bool> {
    let filtering = !app.outline_query.is_empty();
    match key.code {
        KeyCode::Esc => {
            if filtering {
                // Clear filter first; second Esc closes the outline.
                app.outline_query.clear();
                app.update_outline(true);
            } else {
                app.mode = Mode::Read;
            }
        }
        KeyCode::Enter => app.jump_to_outline_selection(),
        KeyCode::Down => outline_move(app, 1),
        KeyCode::Up => outline_move(app, -1),
        KeyCode::PageDown => outline_move(app, outline_page_step(app)),
        KeyCode::PageUp => outline_move(app, -outline_page_step(app)),
        KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            outline_move(app, outline_page_step(app));
        }
        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            outline_move(app, -outline_page_step(app));
        }
        // Ctrl-j/k always move, even while filtering.
        KeyCode::Char('j') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            outline_move(app, 1);
        }
        KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            outline_move(app, -1);
        }
        // Empty query: bare j/k navigate. Once filtering, they type into the query.
        KeyCode::Char('j') if !filtering => outline_move(app, 1),
        KeyCode::Char('k') if !filtering => outline_move(app, -1),
        KeyCode::Home => {
            if !app.outline_results.is_empty() {
                app.outline_state.select(Some(0));
            }
        }
        KeyCode::End => {
            let n = app.outline_results.len();
            if n > 0 {
                app.outline_state.select(Some(n - 1));
            }
        }
        KeyCode::Backspace => {
            app.outline_query.pop();
            app.update_outline(filtering && app.outline_query.is_empty());
        }
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.outline_query.push(c);
            app.update_outline(false);
        }
        _ => {}
    }
    Ok(false)
}

fn outline_label(h: &HeadingHit) -> String {
    let indent = "  ".repeat(h.level.saturating_sub(1) as usize);
    format!("{indent}{}", h.title)
}

fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let chunks = TuiLayout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .split(area);

    let title = app
        .page
        .as_ref()
        .map(|p| {
            if let Some(from) = &app.redirected_from {
                format!("{}  (from {from})", p.title)
            } else {
                p.title.clone()
            }
        })
        .unwrap_or_else(|| "nw".into());
    f.render_widget(
        Paragraph::new(title).style(Style::default().add_modifier(Modifier::BOLD)),
        chunks[0],
    );

    let body = chunks[1];
    app.body_area = body;
    let view_w = body.width as usize;
    let view_h = body.height as usize;
    app.view_w = view_w.max(1);
    app.view_h = view_h.max(1);
    if view_w != app.wrap_width && view_w > 0 {
        app.wrap_width = view_w;
        app.relayout();
    }
    sync_selected_link_to_viewport(app);

    draw_body(f, app, body, view_w, view_h);

    // Help metrics must be ready before the status line (same frame as open).
    let help_popup = if matches!(app.mode, Mode::Help) {
        Some(prepare_help_layout(app, area))
    } else {
        None
    };

    let status = match app.mode {
        Mode::Find => format!("/{}_", app.find_query),
        Mode::Fuzzy => {
            if app.page.is_none() && !app.status.is_empty() {
                format!("fuzzy: {}_  — {}", app.fuzzy_query, app.status)
            } else {
                format!("fuzzy: {}_", app.fuzzy_query)
            }
        }
        Mode::Search => {
            let n = app.search_results.len();
            if app.search_query.is_empty() {
                "search: type a phrase · Enter open · Esc close".into()
            } else {
                format!("search: {}_  ({n} hits)", app.search_query)
            }
        }
        Mode::Outline => {
            if app.outline_query.is_empty() {
                "outline · jk move · type to filter · Enter jump · Esc close".into()
            } else {
                format!(
                    "outline: {}_  (C-j/C-k/arrows/C-u/C-d move · Esc clear)",
                    app.outline_query
                )
            }
        }
        Mode::Help => {
            if app.help_scrollable {
                "Help · jk/wheel scroll · Esc close".into()
            } else {
                "Help · Esc close".into()
            }
        }
        Mode::Read => {
            let mut parts: Vec<String> = Vec::new();
            if !app.find_matches.is_empty() {
                parts.push(format!(
                    "Match {} of {}",
                    app.find_idx + 1,
                    app.find_matches.len()
                ));
            }
            if app.table_ui.is_some() {
                parts.push(table_ui_status(app));
            } else {
                if let Some(link) = selected_link_status(app) {
                    parts.push(link);
                }
                if !app.status.is_empty()
                    && !app.status.starts_with("Match ")
                    && !app.status.starts_with('→')
                    && !app.status.starts_with('↗')
                {
                    parts.push(app.status.clone());
                }
            }
            if parts.is_empty() {
                "q quit · ? help · f jump · s search · S sort · Z zebra · t outline · / find · Tab links"
                    .into()
            } else {
                parts.join(" · ")
            }
        }
    };
    f.render_widget(Paragraph::new(status), chunks[2]);

    match app.mode {
        Mode::Fuzzy => draw_fuzzy(f, app, area),
        Mode::Search => draw_search(f, app, area),
        Mode::Outline => draw_outline(f, app, area),
        Mode::Help => {
            if let Some(popup) = help_popup {
                draw_help(f, app, popup);
            }
        }
        _ => {}
    }
}

/// Pick next/prev find hit index relative to an anchor `(row, cell)`.
///
/// `skip` is an optional hit index to ignore (the current match). When nothing
/// matches in that direction and `wrap` is set, returns the first/last hit.
fn pick_find_index(
    hits: &[(usize, usize, usize)],
    anchor_row: usize,
    anchor_cell: usize,
    reverse: bool,
    wrap: bool,
    skip: Option<usize>,
) -> Option<usize> {
    if hits.is_empty() {
        return None;
    }
    let mut best: Option<usize> = None;
    for (i, &(row, start, end)) in hits.iter().enumerate() {
        if skip == Some(i) {
            continue;
        }
        let after = row > anchor_row || (row == anchor_row && start >= anchor_cell);
        let before = row < anchor_row || (row == anchor_row && end <= anchor_cell);
        if reverse && !before || !reverse && !after {
            continue;
        }
        best = Some(match best {
            None => i,
            Some(j) => {
                let (jr, js, je) = hits[j];
                if reverse {
                    if row > jr || (row == jr && end > je) {
                        i
                    } else {
                        j
                    }
                } else if row < jr || (row == jr && start < js) {
                    i
                } else {
                    j
                }
            }
        });
    }
    best.or_else(|| {
        if wrap {
            Some(if reverse { hits.len() - 1 } else { 0 })
        } else {
            None
        }
    })
}

/// Collect non-overlapping in-page find hits as `(row, start_cell, end_cell)`.
fn collect_find_matches(rows: &[Vec<crate::layout::Cell>], query: &str) -> Vec<(usize, usize, usize)> {
    let mut out = Vec::new();
    if query.is_empty() {
        return out;
    }
    let q_chars: Vec<char> = query.to_lowercase().chars().collect();
    let q_len = q_chars.len();
    if q_len == 0 {
        return out;
    }
    for (yi, row) in rows.iter().enumerate() {
        // One lowercase char per cell so indices stay aligned with layout cells.
        let lower: Vec<char> = row
            .iter()
            .map(|c| c.ch.to_lowercase().next().unwrap_or(c.ch))
            .collect();
        let mut i = 0usize;
        while i + q_len <= lower.len() {
            if lower[i..i + q_len] == q_chars[..] {
                out.push((yi, i, i + q_len));
                i += q_len;
            } else {
                i += 1;
            }
        }
    }
    out
}

fn draw_body(f: &mut Frame, app: &App, area: Rect, view_w: usize, view_h: usize) {
    let mut lines: Vec<Line> = Vec::new();
    let y0 = app.scroll_y;
    let x0 = app.scroll_x;
    for yi in y0..y0 + view_h {
        let Some(row) = app.layout.rows.get(yi) else {
            lines.push(Line::from(""));
            continue;
        };
        let mut spans = Vec::new();
        let mut col = 0usize;
        let mut skip = x0;
        for (cell_idx, cell) in row.iter().enumerate() {
            let w = unicode_width::UnicodeWidthChar::width(cell.ch).unwrap_or(0);
            if skip > 0 {
                if skip >= w {
                    skip -= w;
                    continue;
                }
                skip = 0;
            }
            if col + w > view_w {
                break;
            }
            let mut style = Style::default();
            // Zebra underlay first so fg colors (bugstatus, maps) keep reading.
            if app.zebra_tables && cell.stripe {
                style = style.bg(Color::Rgb(32, 36, 44));
            }
            if let Some(name) = cell.color.as_deref() {
                // Wiki {{black|&nbsp;}} / ttymap air & solid rock: leave as the
                // terminal background (same as the web's black-on-black voids).
                if !(name == "black" && cell.ch.is_whitespace()) {
                    if let Some(c) = wiki_color(name) {
                        style = style.fg(c);
                    }
                }
            }
            if cell.bold {
                style = style.add_modifier(Modifier::BOLD);
            }
            if cell.italic {
                style = style.add_modifier(Modifier::ITALIC);
            }
            // Find highlights use backgrounds so they stay distinct from link
            // underline / reverse selection.
            if let Some(is_current) = app.find_hit_at(yi, cell_idx) {
                style = if is_current {
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Yellow)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                        .fg(Color::Yellow)
                        .bg(Color::Rgb(70, 55, 0))
                };
            } else if cell.highlight {
                // Table sort column focus — cyan, distinct from find (yellow)
                // and link selection (reverse).
                style = Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD);
            } else if let Some(idx) = cell.link_idx {
                style = style.add_modifier(Modifier::UNDERLINED);
                if app.selected_link == Some(idx) {
                    style = style.add_modifier(Modifier::REVERSED);
                }
            }
            spans.push(TuiSpan::styled(cell.ch.to_string(), style));
            col += w;
        }
        lines.push(Line::from(spans));
    }
    f.render_widget(Paragraph::new(lines), area);
}

/// Map NetHackWiki color template names to terminal colors.
fn wiki_color(name: &str) -> Option<Color> {
    match name {
        "red" | "brightred" => Some(Color::Red),
        "green" | "brightgreen" => Some(Color::Green),
        "blue" => Some(Color::Blue),
        "brightblue" => Some(Color::LightBlue),
        "cyan" | "brightcyan" => Some(Color::Cyan),
        "magenta" | "brightmagenta" => Some(Color::Magenta),
        "yellow" | "orange" => Some(Color::Yellow),
        "brown" => Some(Color::Rgb(180, 110, 50)),
        "purple" => Some(Color::Magenta),
        "white" => Some(Color::White),
        "black" => Some(Color::DarkGray),
        "lightgray" | "lightgrey" | "gray" | "grey" => Some(Color::Gray),
        "darkgray" | "darkgrey" => Some(Color::DarkGray),
        _ => None,
    }
}

fn draw_fuzzy(f: &mut Frame, app: &mut App, area: Rect) {
    let popup = centered_rect(70, 70, area);
    f.render_widget(Clear, popup);
    let block = Block::default()
        .title(format!(" Jump to page — {}", app.fuzzy_query))
        .borders(Borders::ALL);
    let inner = block.inner(popup);
    f.render_widget(block, popup);
    let items: Vec<ListItem> = app
        .fuzzy_results
        .iter()
        .map(|t| ListItem::new(t.as_str()))
        .collect();
    let list = List::new(items)
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol("› ");
    f.render_stateful_widget(list, inner, &mut app.fuzzy_state);
}

fn draw_search(f: &mut Frame, app: &mut App, area: Rect) {
    let popup = centered_rect(80, 75, area);
    f.render_widget(Clear, popup);
    let block = Block::default()
        .title(format!(" Full-text search — {}", app.search_query))
        .borders(Borders::ALL);
    let inner = block.inner(popup);
    f.render_widget(block, popup);
    let items: Vec<ListItem> = app
        .search_results
        .iter()
        .map(|hit| {
            let snippet = if hit.snippet.is_empty() {
                String::new()
            } else {
                format!("\n  {}", hit.snippet)
            };
            ListItem::new(format!("{}{snippet}", hit.title))
        })
        .collect();
    let list = List::new(items)
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol("› ");
    f.render_stateful_widget(list, inner, &mut app.search_state);
}

fn draw_outline(f: &mut Frame, app: &mut App, area: Rect) {
    let popup = centered_rect(70, 70, area);
    f.render_widget(Clear, popup);
    let page = app
        .page
        .as_ref()
        .map(|p| p.title.as_str())
        .unwrap_or("page");
    let title = if app.outline_query.is_empty() {
        format!(" Outline — {page} ")
    } else {
        format!(" Outline — {page} — filter: {} ", app.outline_query)
    };
    let block = Block::default().title(title).borders(Borders::ALL);
    let inner = block.inner(popup);
    f.render_widget(block, popup);
    let items: Vec<ListItem> = app
        .outline_results
        .iter()
        .filter_map(|&i| app.layout.headings.get(i))
        .map(|h| ListItem::new(outline_label(h)))
        .collect();
    let list = List::new(items)
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol("› ");
    f.render_stateful_widget(list, inner, &mut app.outline_state);
}

fn help_text() -> &'static str {
    "\
nw — NetHackWiki reader

Navigation
  hjkl / arrows     scroll (h/l horizontal)
  mouse wheel       scroll (shift/trackpad for horizontal)
  Ctrl-u / Ctrl-d   half page
  gg / G / Home/End top / bottom
  PgUp/PgDn/Space   page

Links
  Tab / Shift-Tab   next / previous visible link
  click             select link; click again to follow
  Enter             follow (wiki in-app, http in browser)
  b / Backspace     back (restores position)

Tables
  S                 start sorting the table in view
  Tab / Shift-Tab   choose column (cyan highlight)
  Enter / s         sort by that column (again toggles asc/desc)
  Esc               clear sort and restore wiki order
  Z                 toggle zebra striping (alternate row backgrounds)

Other
  f                 fuzzy page jump (Ctrl-j/k or Ctrl-n/p move)
  s                 full-text search (Ctrl-j/k or Ctrl-n/p move)
  t                 page outline (jk move; type to filter; Enter jumps)
  / then n / N      in-page find
  o                 open page in browser
  ?                 this help
  q                 quit"
}

fn handle_help(app: &mut App, key: KeyEvent) -> Result<bool> {
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?') | KeyCode::Enter => {
            app.close_help();
        }
        KeyCode::Char('j') | KeyCode::Down => app.scroll_help(1),
        KeyCode::Char('k') | KeyCode::Up => app.scroll_help(-1),
        KeyCode::PageDown | KeyCode::Char(' ') => {
            let step = app.help_view_h.max(1) as isize;
            app.scroll_help(step);
        }
        KeyCode::PageUp => {
            let step = app.help_view_h.max(1) as isize;
            app.scroll_help(-step);
        }
        KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            let step = (app.help_view_h.max(1) as isize / 2).max(1);
            app.scroll_help(step);
        }
        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            let step = (app.help_view_h.max(1) as isize / 2).max(1);
            app.scroll_help(-step);
        }
        KeyCode::Home | KeyCode::Char('g') => app.help_scroll = 0,
        KeyCode::End | KeyCode::Char('G') => {
            let max = help_text()
                .lines()
                .count()
                .saturating_sub(app.help_view_h.max(1));
            app.help_scroll = max;
        }
        // Other keys still dismiss — keeps help easy to leave.
        _ => app.close_help(),
    }
    Ok(false)
}

/// Size/scroll state for help — call before drawing the status line.
fn prepare_help_layout(app: &mut App, area: Rect) -> Rect {
    let lines: Vec<&str> = help_text().lines().collect();
    let line_count = lines.len();
    let content_w = lines
        .iter()
        .map(|l| unicode_width::UnicodeWidthStr::width(*l))
        .max()
        .unwrap_or(40) as u16;

    // Fit to content when possible; leave a 1-row margin on each edge.
    let max_w = area.width.saturating_sub(2).max(20);
    let max_h = area.height.saturating_sub(2).max(5);
    let popup_w = (content_w.saturating_add(4)).clamp(24, max_w);
    let desired_h = (line_count as u16).saturating_add(2).max(5);
    let popup_h = desired_h.min(max_h);
    let inner_h = popup_h.saturating_sub(2).max(1) as usize;
    let max_scroll = line_count.saturating_sub(inner_h);
    app.help_view_h = inner_h;
    app.help_scrollable = max_scroll > 0;
    if app.help_scroll > max_scroll {
        app.help_scroll = max_scroll;
    }

    Rect {
        x: area.x + (area.width.saturating_sub(popup_w)) / 2,
        y: area.y + (area.height.saturating_sub(popup_h)) / 2,
        width: popup_w,
        height: popup_h,
    }
}

fn draw_help(f: &mut Frame, app: &App, popup: Rect) {
    f.render_widget(Clear, popup);
    let max_scroll = help_text()
        .lines()
        .count()
        .saturating_sub(app.help_view_h.max(1));
    let title = if app.help_scrollable {
        format!(" Help · {}/{} ", app.help_scroll + 1, max_scroll + 1)
    } else {
        " Help ".into()
    };
    // No wrap: line count matches scroll units (help lines are short).
    let p = Paragraph::new(help_text())
        .block(Block::default().title(title).borders(Borders::ALL))
        .scroll((app.help_scroll as u16, 0));
    f.render_widget(p, popup);
}

fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vert = TuiLayout::vertical([
        Constraint::Percentage((100 - percent_y) / 2),
        Constraint::Percentage(percent_y),
        Constraint::Percentage((100 - percent_y) / 2),
    ])
    .split(area);
    TuiLayout::horizontal([
        Constraint::Percentage((100 - percent_x) / 2),
        Constraint::Percentage(percent_x),
        Constraint::Percentage((100 - percent_x) / 2),
    ])
    .split(vert[1])[1]
}

pub fn ensure_db_or_hint(data_dir: Option<&PathBuf>) -> Result<()> {
    let path = db_path(data_dir);
    if path.is_file() {
        return Ok(());
    }
    bail!(
        "No offline wiki at {}.\nRun `nw update` first.",
        path.display()
    );
}

#[cfg(test)]
mod tests {
    use super::{collect_find_matches, fuzzy_filter, link_at_viewport, pick_find_index};
    use crate::document::{Block, Document, LinkTarget, Span};
    use crate::layout::layout_document;

    #[test]
    fn find_next_index_from_anchor() {
        // rows: match at (0,0-3), (2,5-8), (5,1-4)
        let hits = vec![(0, 0, 3), (2, 5, 8), (5, 1, 4)];
        // After first hit → second
        assert_eq!(
            pick_find_index(&hits, 0, 3, false, true, Some(0)),
            Some(1)
        );
        // Before second hit → first
        assert_eq!(
            pick_find_index(&hits, 2, 5, true, true, Some(1)),
            Some(0)
        );
        // From scrolled viewport at row 3 → third
        assert_eq!(
            pick_find_index(&hits, 3, 0, false, true, None),
            Some(2)
        );
        // Past last → wrap to first
        assert_eq!(
            pick_find_index(&hits, 5, 4, false, true, Some(2)),
            Some(0)
        );
    }

    #[test]
    fn find_matches_cover_all_occurrences() {
        let doc = Document {
            blocks: vec![Block::Paragraph {
                spans: vec![Span::Text("shop and shopkeeper in the shop".into())],
            }],
        };
        let layout = layout_document(&doc, 80);
        let hits = collect_find_matches(&layout.rows, "shop");
        assert!(hits.len() >= 3, "expected ≥3 shop hits, got {hits:?}");
        // First hit starts at cell 0 on the first non-empty row with text.
        let (row, start, end) = hits[0];
        assert_eq!(end - start, 4);
        let slice: String = layout.rows[row][start..end].iter().map(|c| c.ch).collect();
        assert_eq!(slice.to_lowercase(), "shop");
    }

    #[test]
    fn fuzzy_uppercase_query_does_not_panic() {
        // Regression: nucleo panics if ignore_case needle isn't lowercased
        // (e.g. typing "Yo" while jumping to "Amulet of Yendor").
        let titles = vec![
            "Amulet of Yendor".into(),
            "Jumping".into(),
            "You".into(),
            "Yeenoghu".into(),
        ];
        let hits = fuzzy_filter(&titles, "Yo", 10);
        assert!(
            hits.iter().any(|t| t.contains("Yendor") || t == "You"),
            "{hits:?}"
        );
        let _ = fuzzy_filter(&titles, "YOU", 10);
        let _ = fuzzy_filter(&titles, "Y", 10);
    }

    #[test]
    fn mouse_hit_tests_links() {
        let doc = Document {
            blocks: vec![Block::Paragraph {
                spans: vec![
                    Span::Text("See ".into()),
                    Span::Link {
                        text: vec![Span::Text("wish".into())],
                        target: LinkTarget::Wiki {
                            title: "Wish".into(),
                            section: None,
                        },
                    },
                    Span::Text(" page.".into()),
                ],
            }],
        };
        let layout = layout_document(&doc, 40);
        // "See wish page." — click on 'w' of wish (col 4)
        assert_eq!(link_at_viewport(&layout, 0, 0, 0, 4), Some(0));
        // Click on plain text
        assert_eq!(link_at_viewport(&layout, 0, 0, 0, 0), None);
        assert_eq!(link_at_viewport(&layout, 0, 0, 0, 1), None);
    }
}
