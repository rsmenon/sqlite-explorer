use chrono::Local;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use edtui::{EditorEventHandler, EditorMode, EditorState, Index2, Lines};
use ratatui::widgets::{ListState, TableState};
use std::time::Instant;

use crate::export::ExportFormat;
use crate::sql;
use crate::types::{CellValue, CompletionItem, CompletionKind, HistoryEntry, SortDir};

use super::{App, ConfirmAction, ConfirmDialog, ExportSource, ValueView};

// ─── Query enums ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryPanel {
    Editor,
    Results,
    History,
}

// ─── QueryState ───────────────────────────────────────────────────────────────

pub struct QueryState {
    pub editor: EditorState,
    pub event_handler: EditorEventHandler,
    pub results: Option<Result<crate::types::QueryResult, String>>,
    /// Bumped every time `results` is replaced or cleared — the cache key
    /// for the Results grid's column-width cache (6b), so a stale cache from
    /// a previous result set is never reused. On the success path this
    /// happens inside `install_results` (Fix 4), shared by
    /// `execute_single_statement`, `execute_multi_statement`,
    /// `execute_single_raw`, `paginated_query`, and the `Ctrl+P` EXPLAIN
    /// handler; on the error path, inside `install_error`, shared by the
    /// same sites (the EXPLAIN handler bumps it directly, having no other
    /// error-path work to share). `execute_multi_statement`'s no-select
    /// ("N statements executed") branch also bumps it directly when clearing
    /// `results` to `None`.
    pub results_gen: u64,
    /// Column-width cache for the Results grid (6b): `(gen, grid_width,
    /// x_offset)` -> the `compute_column_widths` output for that exact
    /// combination, reused across frames while none of the three change
    /// (typically true while just scrolling rows, since `results_gen`/width/
    /// x_offset are untouched). Lives here rather than as a local render
    /// variable because render is the only place `compute_column_widths` is
    /// called, but it's `App` state so it survives across frames — same
    /// documented-exception category as the `results_x` pan-follow mutation.
    pub results_width_cache: crate::ui::ColumnWidthCache,
    pub focus: QueryPanel,
    pub history: Vec<HistoryEntry>,
    pub history_state: ListState,
    // ── History search (`/`) ────────────────────────────────────────────────────
    /// Committed filter (case-insensitive substring against the query text) —
    /// live-updated on every keystroke while `history_filter_editing`, so the
    /// visible list is always in sync with `history_filter_buf`.
    pub history_filter: String,
    pub history_filter_editing: bool,
    pub history_filter_buf: String,
    pub results_state: TableState,
    /// Leftmost visible column (panning offset) — kept in sync with
    /// `sel_col` by the render layer (only render knows terminal width).
    pub results_x: usize,
    /// The current-cell cursor column (2a). `h/l`/`0`/`$` move this; `Y`/`v`
    /// act on it.
    pub sel_col: usize,
    pub status: String,
    pub row_detail: Option<usize>,
    /// Field (column) selected within the Row Detail popup (2b).
    pub row_detail_field: usize,
    // ── Client-side filter + sort on the loaded page (2c) ──────────────────────
    pub results_filter: String,
    pub results_filter_editing: bool,
    pub results_filter_buf: String,
    pub results_sort: Option<(usize, SortDir)>,
    // ── Pagination ─────────────────────────────────────────────────────────────
    pub page_size: usize,
    pub current_page: usize,
    pub is_last_page: bool,
    pub original_sql: String,
    pub total_rows: Option<u64>,
    /// True only when `original_sql` came from a single, confirmed
    /// `Statement::Query` — n/N pagination is a no-op otherwise (B13).
    pub paginatable: bool,
    // ── Saved queries pane ─────────────────────────────────────────────────────
    pub saved_pane_visible: bool,
    pub saved_queries: Vec<crate::store::SavedQuery>,
    pub saved_pane_selected: usize,
    pub saved_pane_editing: bool,
    pub saved_pane_edit_buf: String,
    pub saved_pane_delete_confirm: bool,
    // ── Deferred query execution ───────────────────────────────────────────────
    pub pending_query: Option<String>,
    // ── Autocomplete (4a) ──────────────────────────────────────────────────────
    /// Table/view names + SQL keywords, rebuilt in `reload_tables()`.
    pub schema_names: Vec<CompletionItem>,
    pub completion_active: bool,
    pub completions: Vec<CompletionItem>,
    pub completion_selected: usize,
    /// The identifier fragment being completed against (10a/10b) — used to
    /// highlight the matched prefix in the popup.
    pub completion_partial: String,
    /// Total matches found before the `COMPLETION_CAP` truncation (10c) —
    /// lets the popup show a truthful position/total indicator.
    pub completion_total: usize,
}

impl Default for QueryState {
    fn default() -> Self {
        Self {
            editor: EditorState::default(),
            event_handler: EditorEventHandler::default(),
            results: None,
            results_gen: 0,
            results_width_cache: None,
            focus: QueryPanel::Editor,
            history: vec![],
            history_state: ListState::default(),
            history_filter: String::new(),
            history_filter_editing: false,
            history_filter_buf: String::new(),
            results_state: TableState::default(),
            results_x: 0,
            sel_col: 0,
            status: String::from("No query run yet"),
            row_detail: None,
            row_detail_field: 0,
            results_filter: String::new(),
            results_filter_editing: false,
            results_filter_buf: String::new(),
            results_sort: None,
            page_size: 200,
            current_page: 0,
            is_last_page: false,
            original_sql: String::new(),
            total_rows: None,
            paginatable: false,
            saved_pane_visible: false,
            saved_queries: vec![],
            saved_pane_selected: 0,
            saved_pane_editing: false,
            saved_pane_edit_buf: String::new(),
            saved_pane_delete_confirm: false,
            pending_query: None,
            schema_names: vec![],
            completion_active: false,
            completions: vec![],
            completion_selected: 0,
            completion_partial: String::new(),
            completion_total: 0,
        }
    }
}

impl QueryState {
    pub fn current_sql(&self) -> String {
        self.editor
            .lines
            .iter_row()
            .map(|line| line.iter().collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The identifier fragment immediately before the editor cursor, plus the
    /// table name if that fragment follows a `table.` dot-prefix (4a).
    /// Identifier chars are alphanumerics and `_`. Returns `(partial, None)`
    /// for a bare word and `(partial, Some(table))` for `table.partial` —
    /// `partial` may be empty right after the dot.
    pub fn word_before_cursor(&self) -> (String, Option<String>) {
        let row = self.editor.cursor.row;
        let col = self.editor.cursor.col;
        let line: Vec<char> = match self.editor.lines.iter_row().nth(row) {
            Some(l) => l.to_vec(),
            None => return (String::new(), None),
        };
        let col = col.min(line.len());

        let is_ident = |c: char| c.is_alphanumeric() || c == '_';
        let mut start = col;
        while start > 0 && is_ident(line[start - 1]) {
            start -= 1;
        }
        let partial: String = line[start..col].iter().collect();

        if start > 0 && line[start - 1] == '.' {
            let dot = start - 1;
            let mut tstart = dot;
            while tstart > 0 && is_ident(line[tstart - 1]) {
                tstart -= 1;
            }
            if tstart < dot {
                let table: String = line[tstart..dot].iter().collect();
                return (partial, Some(table));
            }
        }
        (partial, None)
    }

    /// `view_len` is the number of rows in the current filtered/sorted view
    /// (2c) — may be smaller than `results.rows.len()` when a filter is
    /// active.
    pub fn scroll_results_down(&mut self, view_len: usize) {
        self.scroll_results_down_by(view_len, 1);
    }

    /// `J` (UX-A): jump `delta` rows down at once, clamped to the view's
    /// last row — same clamping `scroll_results_down` uses for a single row.
    pub fn scroll_results_down_by(&mut self, view_len: usize, delta: usize) {
        if view_len == 0 {
            return;
        }
        let next = match self.results_state.selected() {
            Some(i) => (i + delta).min(view_len - 1),
            None => 0,
        };
        self.results_state.select(Some(next));
    }

    pub fn scroll_results_up(&mut self) {
        self.scroll_results_up_by(1);
    }

    /// `K` (UX-A): jump `delta` rows up at once, clamped to row 0.
    pub fn scroll_results_up_by(&mut self, delta: usize) {
        if let Some(Ok(_)) = self.results {
            let prev = match self.results_state.selected() {
                Some(i) => i.saturating_sub(delta),
                None => 0,
            };
            self.results_state.select(Some(prev));
        }
    }

    /// `G`/`End` (UX-A): jump to the last row of the current filtered/sorted
    /// view.
    pub fn select_last_results_row(&mut self, view_len: usize) {
        if view_len == 0 {
            return;
        }
        self.results_state.select(Some(view_len - 1));
    }

    /// `view_len` is the number of entries in the current filtered History
    /// view (`/` search) — may be smaller than `history.len()` when a filter
    /// is active. Mirrors `scroll_results_down`'s view-index pattern.
    pub fn scroll_history_down(&mut self, view_len: usize) {
        if view_len == 0 {
            return;
        }
        let next = match self.history_state.selected() {
            Some(i) => (i + 1).min(view_len - 1),
            None => 0,
        };
        self.history_state.select(Some(next));
    }

    pub fn scroll_history_up(&mut self, view_len: usize) {
        if view_len == 0 {
            return;
        }
        let prev = match self.history_state.selected() {
            Some(0) | None => 0,
            Some(i) => i - 1,
        };
        self.history_state.select(Some(prev));
    }
}

/// Row indices into `history` whose query text contains `filter`
/// case-insensitively (empty/whitespace-only `filter` matches everything) —
/// pure logic shared by the History panel's live filtering (as the user
/// types) and its `j`/`k` navigation + `Enter`-to-load, both of which must
/// resolve through this same view rather than indexing `history` directly.
pub fn filter_history_indices(history: &[HistoryEntry], filter: &str) -> Vec<usize> {
    let needle = filter.trim().to_lowercase();
    if needle.is_empty() {
        return (0..history.len()).collect();
    }
    history
        .iter()
        .enumerate()
        .filter(|(_, h)| h.query.to_lowercase().contains(&needle))
        .map(|(i, _)| i)
        .collect()
}

/// Strip trailing `;` (and any whitespace around them) from `sql` (B1).
/// `sqlparser` happily accepts a trailing `;` as part of a single
/// `Statement::Query` (e.g. `"SELECT 1;"`), but `execute_single_statement`
/// wraps that raw text as `SELECT * FROM ({raw_sql}) LIMIT ...` — with the
/// semicolon still embedded, that wrapped SQL is a syntax error at the `;`.
/// Loops to a fixed point so repeats (`"SELECT 1 ; ;"`) are fully stripped;
/// only trailing semicolons are touched, never ones inside the statement.
fn strip_trailing_semicolons(sql: &str) -> &str {
    let mut s = sql.trim_end();
    while let Some(stripped) = s.strip_suffix(';') {
        s = stripped.trim_end();
    }
    s
}

/// Truncate `s` to at most `max` chars (char-safe), appending `...` when
/// truncated. Used to build the destructive-statement preview shown in the
/// confirm dialog.
fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() > max {
        let truncated: String = s.chars().take(max.saturating_sub(3)).collect();
        format!("{truncated}...")
    } else {
        s.to_string()
    }
}

/// Derive a saved query's title from its SQL (UX-D), replacing the old
/// literal "New Query" default: the first line, internal whitespace
/// collapsed to single spaces (so indentation/tabs don't bloat the title),
/// then char-safely truncated via `truncate_chars` — falling back to "New
/// Query" when that's empty (blank SQL, or a first line that's blank/only
/// whitespace).
fn derive_query_title(sql: &str) -> String {
    let first_line = sql.lines().next().unwrap_or("");
    let collapsed = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        "New Query".to_string()
    } else {
        truncate_chars(&collapsed, 40)
    }
}

/// Outcome of fetching one page of a paginated query result (B14), computed
/// as pure logic from the fetched `row_count` — extracted from
/// `paginated_query` (Fix 8) so its tests exercise the exact function the
/// app runs rather than a hand-copied mirror.
#[derive(Debug, PartialEq)]
enum PageOutcome {
    /// Landed past the end of the result set (e.g. `page` is an exact
    /// multiple of `page_size`) — the caller should revert to the previous
    /// page's state instead of showing an empty grid.
    PastEnd { total_rows: u64 },
    /// A real page was loaded.
    Loaded {
        is_last: bool,
        /// `Some` only once the true total is known (the last page was
        /// reached) — `None` while more pages might still follow.
        total_rows: Option<u64>,
    },
}

/// Classify a freshly-fetched page (B14): `row_count == 0 && page > 0` means
/// the fetch landed past the end (an exact multiple of `page_size`, e.g. 400
/// total rows at `page_size` 200 landing on page 2) rather than a genuinely
/// empty result set (which is only possible at `page == 0`).
fn classify_page(page: usize, row_count: usize, page_size: usize) -> PageOutcome {
    if row_count == 0 && page > 0 {
        return PageOutcome::PastEnd {
            total_rows: (page * page_size) as u64,
        };
    }
    let is_last = row_count < page_size;
    PageOutcome::Loaded {
        is_last,
        total_rows: if is_last {
            Some((page * page_size + row_count) as u64)
        } else {
            None
        },
    }
}

/// Gating logic shared by `next_page`/`prev_page` (Fix 8): pagination is
/// available at all only when `paginatable`; within that, forward movement
/// is blocked on the last page, backward movement is blocked on the first.
fn page_nav_enabled(
    paginatable: bool,
    is_last_page: bool,
    current_page: usize,
    forward: bool,
) -> bool {
    if !paginatable {
        return false;
    }
    if forward {
        !is_last_page
    } else {
        current_page > 0
    }
}

// ─── App::handle_query, run_query, export_csv ─────────────────────────────────

impl App {
    /// Reset the 2a/2b/2c per-results view state (cell cursor, row-detail
    /// field, client-side filter/sort) — called whenever `query.results` is
    /// replaced with a genuinely new result set, since the old view state
    /// (e.g. a sort on column 4) wouldn't make sense against different data.
    fn reset_results_view(&mut self) {
        self.query.sel_col = 0;
        self.query.row_detail_field = 0;
        self.query.results_filter.clear();
        self.query.results_filter_editing = false;
        self.query.results_filter_buf.clear();
        self.query.results_sort = None;
    }

    /// Install a freshly-fetched result set as `query.results` (Fix 4):
    /// selects row 0 iff `res` is non-empty, resets the 2a/2b/2c per-results
    /// view state, and bumps `results_gen`. Shared by every site that
    /// replaces `query.results` with a successful result —
    /// `execute_single_statement`, `execute_multi_statement`,
    /// `execute_single_raw`, `paginated_query`, and the Ctrl+P EXPLAIN
    /// handler. Callers still set their own pagination fields
    /// (`original_sql`, `paginatable`, `current_page`, `is_last_page`,
    /// `total_rows`), status text, `reload_tables()` gating, and
    /// `focus`/history recording — those differ per site.
    fn install_results(&mut self, res: crate::types::QueryResult) {
        let row_count = res.rows.len();
        self.query
            .results_state
            .select(if row_count > 0 { Some(0) } else { None });
        self.query.results_x = 0;
        self.query.row_detail = None;
        self.reset_results_view();
        self.query.results = Some(Ok(res));
        self.query.results_gen = self.query.results_gen.wrapping_add(1);
    }

    /// Install a query-execution error as `query.status`/`query.results`
    /// (Fix 4): a `QueryInterruptGuard`-raised interrupt always becomes the
    /// same calm "Query cancelled" status/result (B5), regardless of call
    /// site; otherwise `err_content` becomes the `results` payload and
    /// `status` becomes the status line verbatim — both pre-formatted by the
    /// caller, since sites disagree on wording (e.g. the batch path's
    /// "Error in statement N: " prefix, present in both `err_content` and
    /// `status` there, but only in `status` for a single statement). Always
    /// bumps `results_gen`.
    fn install_error(&mut self, err: &anyhow::Error, err_content: String, status: String) {
        if crate::db::is_interrupt_error(err) {
            self.query.status = "Query cancelled".to_string();
            self.query.results = Some(Err("Query cancelled".to_string()));
        } else {
            self.query.status = status;
            self.query.results = Some(Err(err_content));
        }
        self.query.results_gen = self.query.results_gen.wrapping_add(1);
    }

    /// Record one executed query in the in-memory history (newest first,
    /// capped at 200) and write it through to the persistent store (4b) —
    /// history survives restarts. No store write when no DB is open (there is
    /// no path to scope the entry to).
    /// Record one executed query. If the newest in-memory entry has
    /// identical query text (consecutive repeat — the common "re-run the
    /// same SELECT" case), its timestamp/success are refreshed in place
    /// instead of inserting a duplicate row (7b); a *different* query
    /// interleaved in between still gets its own new entry. Mirrored in
    /// `Store::add_history` for the persisted table.
    fn record_history(&mut self, query: &str, success: bool) {
        // Full date+time (7) — matches what `store.add_history` already
        // persists, so restored and in-session entries are never mixed
        // formats. Display-time shortening to time-only for "today" happens
        // at render (`ui::query::history_display_ts`).
        let ts = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        match self.query.history.first_mut() {
            Some(newest) if newest.query == query => {
                newest.timestamp = ts;
                newest.success = success;
            }
            _ => {
                self.query.history.insert(
                    0,
                    HistoryEntry {
                        query: query.to_string(),
                        timestamp: ts,
                        success,
                    },
                );
                if self.query.history.len() > 200 {
                    self.query.history.truncate(200);
                }
            }
        }
        if let (Some(store), Some(db)) = (&self.store, &self.db) {
            let _ = store.add_history(query, &db.path, success);
        }
    }

    pub fn run_query(&mut self) {
        let raw_sql = match self.query.pending_query.take() {
            Some(sql) => sql,
            None => {
                let sql = self.query.current_sql();
                sql.trim().to_string()
            }
        };
        if raw_sql.is_empty() {
            return;
        }

        if self.db.is_none() {
            let err = "No database open. Press I to open Info/Settings.".to_string();
            self.query.status = err.clone();
            self.query.results = Some(Err(err));
            self.query.results_gen = self.query.results_gen.wrapping_add(1);
            self.record_history(&raw_sql, false);
            return;
        }

        // Try to parse with sqlparser for multi-statement + destructive detection.
        match sql::parse_sql(&raw_sql) {
            Ok(stmts) => {
                let destructive_lines: Vec<String> = stmts
                    .iter()
                    .filter(|s| sql::is_destructive_stmt(s))
                    .map(|s| truncate_chars(&s.to_string(), 80))
                    .collect();

                if !destructive_lines.is_empty() {
                    // Read-only (2): SQLite would reject the write anyway —
                    // skip the confirm dialog entirely rather than making the
                    // user click through "Yes" only to hit a SQLite error.
                    if self.readonly {
                        self.reject_destructive_readonly(&raw_sql);
                        return;
                    }
                    self.confirm_dialog = Some(ConfirmDialog {
                        message: "Execute destructive query?".to_string(),
                        destructive_lines,
                        raw_sql,
                        yes_selected: false, // default to No (safer)
                        action: ConfirmAction::Query,
                    });
                    return;
                }

                self.execute_parsed(&raw_sql, &stmts);
            }
            Err(_) => {
                // sqlparser couldn't classify this SQL. Don't silently skip the
                // destructive-statement guard just because parsing failed (B5).
                if sql::is_destructive_raw(&raw_sql) {
                    if self.readonly {
                        self.reject_destructive_readonly(&raw_sql);
                        return;
                    }
                    self.confirm_dialog = Some(ConfirmDialog {
                        message: "Execute destructive query?".to_string(),
                        destructive_lines: vec![truncate_chars(&raw_sql, 80)],
                        raw_sql: raw_sql.clone(),
                        yes_selected: false,
                        action: ConfirmAction::Query,
                    });
                    return;
                }
                self.execute_single_raw(&raw_sql);
            }
        }
    }

    /// (2) A destructive statement in a read-only session: skip the confirm
    /// dialog (there's nothing to confirm — SQLite will reject the write
    /// unconditionally) and go straight to a status message, recorded as a
    /// failed history entry like every other rejected query.
    fn reject_destructive_readonly(&mut self, raw_sql: &str) {
        let msg = "Read-only session \u{2014} restart with --write to run this".to_string();
        self.query.status = msg.clone();
        self.set_status(msg);
        self.record_history(raw_sql, false);
    }

    /// Execute after the user confirmed a destructive query.
    pub fn execute_confirmed(&mut self, raw_sql: &str) {
        match sql::parse_sql(raw_sql) {
            Ok(stmts) => self.execute_parsed(raw_sql, &stmts),
            Err(_) => self.execute_single_raw(raw_sql),
        }
    }

    /// Dispatch a successfully-parsed statement list to the single- or
    /// multi-statement execution path.
    fn execute_parsed(&mut self, raw_sql: &str, stmts: &[sqlparser::ast::Statement]) {
        if stmts.len() == 1 {
            self.execute_single_statement(raw_sql, &stmts[0]);
        } else {
            self.execute_multi_statement(raw_sql, stmts);
        }
    }

    /// Single-statement fast path (the overwhelming majority of queries):
    /// execute the user's raw text verbatim rather than the sqlparser
    /// re-serialization (B6). The AST is used only to decide whether this is
    /// a `Statement::Query` eligible for LIMIT/OFFSET pagination (B13).
    fn execute_single_statement(&mut self, raw_sql: &str, stmt: &sqlparser::ast::Statement) {
        let db = match &self.db {
            Some(db) => db,
            None => return,
        };

        let is_query = matches!(stmt, sqlparser::ast::Statement::Query(_));
        let page_size = self.query.page_size;
        // (B1) Strip trailing `;`/whitespace before wrapping — sqlparser
        // accepts a trailing `;` as part of a single Statement::Query, but
        // the wrapped form below would otherwise break at the embedded `;`.
        let clean_sql = strip_trailing_semicolons(raw_sql);
        let exec_sql = if is_query {
            format!("SELECT * FROM ({clean_sql}) LIMIT {page_size} OFFSET 0")
        } else {
            clean_sql.to_string()
        };

        let start = Instant::now();
        // (B5) Esc/Ctrl+C during this synchronous call interrupts it via
        // SQLite's own interrupt handle — see `QueryInterruptGuard`.
        let result = {
            let _interrupt_guard = crate::db::QueryInterruptGuard::new(&db.conn);
            db.execute_query(&exec_sql)
        };
        match result {
            Ok(res) => {
                let elapsed = start.elapsed();
                let row_count = res.rows.len();
                self.query.status = format!(
                    "{} row{} returned in {:.1}ms",
                    row_count,
                    if row_count == 1 { "" } else { "s" },
                    elapsed.as_secs_f64() * 1000.0,
                );
                if is_query {
                    // Page 0's fetch is never the `PastEnd` case (that only
                    // fires for `page > 0`), so this is always `Loaded`.
                    let PageOutcome::Loaded {
                        is_last,
                        total_rows,
                    } = classify_page(0, row_count, page_size)
                    else {
                        unreachable!("classify_page(0, ..) is always Loaded")
                    };
                    // Stored stripped (B1) — `paginated_query`, Ctrl+Y
                    // copy-all, and export all re-wrap this same string, so a
                    // trailing `;` surviving here would break every one of
                    // them the same way the initial wrap did.
                    self.query.original_sql = clean_sql.to_string();
                    self.query.paginatable = true;
                    self.query.current_page = 0;
                    self.query.is_last_page = is_last;
                    self.query.total_rows = total_rows;
                } else {
                    self.query.original_sql = String::new();
                    self.query.paginatable = false;
                    self.query.current_page = 0;
                    self.query.is_last_page = true;
                    self.query.total_rows = None;
                }
                self.install_results(res);
                self.record_history(raw_sql, true);
                // (B4) Only reload Explore's tables/preview/sidebar for
                // statements that can actually change schema or data —
                // `reload_tables()` -> `load_selected_item()` wipes Explore's
                // preview filter/sort/selection, so running it after every
                // plain SELECT would blow away in-progress Explore state for
                // no reason.
                if !is_query {
                    self.reload_tables();
                }
            }
            Err(e) => {
                let elapsed = start.elapsed();
                let msg = e.to_string();
                let status = format!("Error: {msg} ({:.1}ms)", elapsed.as_secs_f64() * 1000.0);
                self.install_error(&e, msg, status);
                self.query.paginatable = false;
                self.record_history(raw_sql, false);
            }
        }
    }

    /// Multi-statement batch: sqlparser has no span info, so each statement is
    /// re-serialized before execution (acceptable — batches are rare). The
    /// status line makes this visible via the "(batch normalized)" suffix (B6).
    fn execute_multi_statement(&mut self, raw_sql: &str, stmts: &[sqlparser::ast::Statement]) {
        let db = match &self.db {
            Some(db) => db,
            None => return,
        };

        let start = Instant::now();
        // (B5) One guard spans the whole batch: SQLite's interrupt aborts
        // whichever statement is currently executing, and the loop's
        // existing error handling (break on first Err) takes it from there.
        let _interrupt_guard = crate::db::QueryInterruptGuard::new(&db.conn);
        // (sql, result, is_query) for the last SELECT-shaped statement, if any.
        let mut last_select: Option<(String, crate::types::QueryResult, bool)> = None;
        let mut executed = 0usize;
        let mut had_error = false;
        // (B4) True once any statement actually ran through the non-select
        // `execute_batch` branch (i.e. could have written schema or data) —
        // gates the post-batch `reload_tables()` so a batch of pure
        // SELECTs/PRAGMAs doesn't wipe Explore's preview filter/sort/selection.
        let mut any_write = false;

        for (i, stmt) in stmts.iter().enumerate() {
            let stmt_sql = stmt.to_string();
            let is_query = matches!(stmt, sqlparser::ast::Statement::Query(_));
            let is_pragma = stmt_sql.to_uppercase().starts_with("PRAGMA");
            let is_select = is_query || is_pragma;

            if is_select {
                // Only real Statement::Query gets wrapped for pagination (B13).
                let exec_sql = if is_query {
                    let page_size = self.query.page_size;
                    format!("SELECT * FROM ({stmt_sql}) LIMIT {page_size} OFFSET 0")
                } else {
                    stmt_sql.clone()
                };
                match db.execute_query(&exec_sql) {
                    Ok(res) => {
                        last_select = Some((stmt_sql, res, is_query));
                        executed += 1;
                    }
                    Err(e) => {
                        let elapsed = start.elapsed();
                        let msg = format!("Error in statement {}: {e}", i + 1);
                        let status = format!("{msg} ({:.1}ms)", elapsed.as_secs_f64() * 1000.0);
                        self.install_error(&e, msg, status);
                        had_error = true;
                        break;
                    }
                }
            } else {
                match db.conn.execute_batch(&stmt_sql) {
                    Ok(_) => {
                        executed += 1;
                        any_write = true;
                    }
                    Err(e) => {
                        let elapsed = start.elapsed();
                        // `execute_batch` yields a plain `rusqlite::Error`
                        // (not anyhow) — wrap it so `is_interrupt_error`'s
                        // typed downcast check applies the same way as every
                        // other call site.
                        let e = anyhow::Error::from(e);
                        let msg = format!("Error in statement {}: {e}", i + 1);
                        let status = format!("{msg} ({:.1}ms)", elapsed.as_secs_f64() * 1000.0);
                        self.install_error(&e, msg, status);
                        had_error = true;
                        break;
                    }
                }
            }
        }

        if !had_error {
            let elapsed = start.elapsed();
            let time_str = format!("{:.1}ms", elapsed.as_secs_f64() * 1000.0);

            if let Some((original, res, is_query)) = last_select {
                let row_count = res.rows.len();
                // Always page 0 (this is a fresh run) — see the matching
                // comment in `execute_single_statement`.
                let PageOutcome::Loaded {
                    is_last,
                    total_rows,
                } = classify_page(0, row_count, self.query.page_size)
                else {
                    unreachable!("classify_page(0, ..) is always Loaded")
                };
                self.query.paginatable = is_query;
                self.query.original_sql = if is_query { original } else { String::new() };
                self.query.current_page = 0;
                self.query.is_last_page = is_last;
                self.query.total_rows = total_rows;
                self.query.status = format!(
                    "{} row{} returned in {time_str} (batch normalized)",
                    row_count,
                    if row_count == 1 { "" } else { "s" },
                );
                self.install_results(res);
            } else {
                self.query.paginatable = false;
                self.query.original_sql = String::new();
                self.query.status = format!(
                    "{executed} statement{} executed in {time_str} (batch normalized)",
                    if executed == 1 { "" } else { "s" },
                );
                self.query.results = None;
                self.query.results_gen = self.query.results_gen.wrapping_add(1);
            }
            self.record_history(raw_sql, true);
            // (B4) — see the matching comment on `any_write` above.
            if any_write {
                self.reload_tables();
            }
        } else {
            self.record_history(raw_sql, false);
        }
    }

    /// Parse-failure fallback: run the raw text directly, once. No wrap, no
    /// retry — pagination simply isn't available for SQL sqlparser couldn't
    /// classify (B13). Reload is unconditional here (unlike B4's gating in
    /// `execute_single_statement`/`execute_multi_statement`) because sqlparser
    /// couldn't classify this SQL at all — it could be anything, including a
    /// write, so it's not safe to assume it left Explore's state alone.
    fn execute_single_raw(&mut self, raw_sql: &str) {
        let db = match &self.db {
            Some(db) => db,
            None => return,
        };

        self.query.original_sql = String::new();
        self.query.paginatable = false;

        let start = Instant::now();
        // (B5) — see the matching comment in `execute_single_statement`.
        let result = {
            let _interrupt_guard = crate::db::QueryInterruptGuard::new(&db.conn);
            db.execute_query(raw_sql)
        };
        match result {
            Ok(res) => {
                let elapsed = start.elapsed();
                let row_count = res.rows.len();
                self.query.current_page = 0;
                self.query.is_last_page = true;
                self.query.total_rows = Some(row_count as u64);
                self.query.status = format!(
                    "{} row{} returned in {:.1}ms",
                    row_count,
                    if row_count == 1 { "" } else { "s" },
                    elapsed.as_secs_f64() * 1000.0,
                );
                self.install_results(res);
                self.record_history(raw_sql, true);
                self.reload_tables();
            }
            Err(e) => {
                let elapsed = start.elapsed();
                let msg = e.to_string();
                let status = format!("Error: {msg} ({:.1}ms)", elapsed.as_secs_f64() * 1000.0);
                self.install_error(&e, msg, status);
                self.record_history(raw_sql, false);
            }
        }
    }

    pub fn handle_query(&mut self, key: KeyEvent) -> bool {
        // Saved queries pane intercepts all keys when visible
        if self.query.saved_pane_visible {
            return self.handle_saved_pane(key);
        }

        // Results filter input captures all keys while editing (2c)
        if self.query.results_filter_editing {
            match key.code {
                KeyCode::Esc => {
                    self.query.results_filter_editing = false;
                    self.query.results_filter.clear();
                    self.query.results_filter_buf.clear();
                    self.query.results_state.select(None);
                    self.select_first_results_row();
                }
                KeyCode::Enter => {
                    self.query.results_filter_editing = false;
                    self.query.results_filter = self.query.results_filter_buf.trim().to_string();
                    self.query.results_state.select(None);
                    self.select_first_results_row();
                }
                KeyCode::Backspace => {
                    self.query.results_filter_buf.pop();
                }
                KeyCode::Char(c) => {
                    self.query.results_filter_buf.push(c);
                }
                _ => {}
            }
            return true;
        }

        // History filter input captures all keys while editing (`/`) — live
        // updated on every keystroke (not just on Enter), so the visible list
        // tracks the buffer as it's typed. See `filter_history_indices`.
        if self.query.history_filter_editing {
            match key.code {
                KeyCode::Esc => {
                    self.query.history_filter_editing = false;
                    self.query.history_filter.clear();
                    self.query.history_filter_buf.clear();
                    self.query.history_state.select(None);
                    self.select_first_history_row();
                }
                KeyCode::Enter => {
                    self.query.history_filter_editing = false;
                    self.query.history_filter = self.query.history_filter_buf.trim().to_string();
                }
                KeyCode::Backspace => {
                    self.query.history_filter_buf.pop();
                    self.query.history_filter = self.query.history_filter_buf.trim().to_string();
                    self.query.history_state.select(None);
                    self.select_first_history_row();
                }
                KeyCode::Char(c) => {
                    self.query.history_filter_buf.push(c);
                    self.query.history_filter = self.query.history_filter_buf.trim().to_string();
                    self.query.history_state.select(None);
                    self.select_first_history_row();
                }
                _ => {}
            }
            return true;
        }

        // F5: alternate Run (4c) — Ctrl+R shadows edtui's redo in the editor,
        // so a second, unshadowed Run binding is offered (documented in Help).
        if key.code == KeyCode::F(5) {
            let sql = self.query.current_sql().trim().to_string();
            if !sql.is_empty() {
                self.query.pending_query = Some(sql);
                self.query.status = "Running query...".to_string();
            }
            return true;
        }

        // F6: alternate History toggle (5) — works in every Query focus
        // context, including Editor, where Ctrl+H is intercepted as
        // Backspace by many terminals. Semantics mirror Ctrl+H exactly.
        if key.code == KeyCode::F(6) {
            // Unlike Ctrl+H (a no-op while Editor is focused, since it's
            // aliased to Backspace there), F6 can move focus away from the
            // Editor while the autocomplete popup is still active — dismiss
            // it first so it doesn't render on top of the History panel.
            if self.query.completion_active {
                self.dismiss_completions();
            }
            if self.query.focus == QueryPanel::History {
                self.query.focus = QueryPanel::Editor;
            } else {
                self.query.focus = QueryPanel::History;
                if self.query.history_state.selected().is_none() {
                    self.select_first_history_row();
                }
            }
            return true;
        }

        // Ctrl shortcuts work globally in query tab
        if key.modifiers == KeyModifiers::CONTROL {
            match key.code {
                KeyCode::Char('r') => {
                    let sql = self.query.current_sql();
                    let sql = sql.trim().to_string();
                    if !sql.is_empty() {
                        self.query.pending_query = Some(sql);
                        self.query.status = "Running query...".to_string();
                    }
                    return true;
                }
                KeyCode::Char('h') => {
                    // Don't intercept Ctrl+H in Editor — terminals often send it as Backspace
                    if self.query.focus != QueryPanel::Editor {
                        if self.query.focus == QueryPanel::History {
                            self.query.focus = QueryPanel::Editor;
                        } else {
                            self.query.focus = QueryPanel::History;
                            if self.query.history_state.selected().is_none() {
                                self.select_first_history_row();
                            }
                        }
                        return true;
                    }
                }
                KeyCode::Char('e') => {
                    // Open the export dialog (CSV/JSON, full result set) rather
                    // than writing immediately (B4).
                    self.open_export_dialog();
                    return true;
                }
                KeyCode::Char('y') => {
                    // Copy the entire result set as TSV.
                    self.copy_all_results();
                    return true;
                }
                KeyCode::Char('s') => {
                    // Save current query
                    self.save_current_query();
                    return true;
                }
                KeyCode::Char('l') => {
                    // Load saved queries pane
                    self.open_saved_pane();
                    return true;
                }
                KeyCode::Char('p') => {
                    // EXPLAIN QUERY PLAN — always a fresh, non-paginatable result (B10).
                    let sql = self.query.current_sql();
                    let sql = sql.trim().to_string();
                    if sql.is_empty() {
                        return true;
                    }
                    if let Some(db) = &self.db {
                        let explain_sql = format!("EXPLAIN QUERY PLAN {sql}");
                        // (B5) Esc/Ctrl+C during this synchronous call
                        // interrupts it, same as run_query/ANALYZE/COUNT —
                        // EXPLAIN previously ran unguarded.
                        let result = {
                            let _interrupt_guard = crate::db::QueryInterruptGuard::new(&db.conn);
                            db.execute_query(&explain_sql)
                        };
                        match result {
                            Ok(res) => {
                                let row_count = res.rows.len();
                                self.query.status = format!(
                                    "EXPLAIN: {} row{}",
                                    row_count,
                                    if row_count == 1 { "" } else { "s" }
                                );
                                self.install_results(res);
                                self.query.original_sql = String::new();
                                self.query.paginatable = false;
                                self.query.current_page = 0;
                                self.query.is_last_page = true;
                                self.query.total_rows = None;
                                self.query.focus = QueryPanel::Results;
                            }
                            Err(e) => {
                                if crate::db::is_interrupt_error(&e) {
                                    self.query.status = "EXPLAIN cancelled".to_string();
                                    self.query.results = Some(Err("EXPLAIN cancelled".to_string()));
                                } else {
                                    self.query.status = format!("EXPLAIN error: {e}");
                                    self.query.results = Some(Err(e.to_string()));
                                }
                                self.query.results_gen = self.query.results_gen.wrapping_add(1);
                            }
                        }
                    }
                    return true;
                }
                _ => {}
            }
        }

        match self.query.focus {
            QueryPanel::Editor => {
                // Completion popup intercepts its navigation keys first (4a).
                // (The global Tab/BackTab focus handler has its own guard for
                // this — see handle_event.)
                if self.query.completion_active {
                    match key.code {
                        KeyCode::Tab | KeyCode::Down => {
                            self.completion_next();
                            return true;
                        }
                        KeyCode::BackTab | KeyCode::Up => {
                            self.completion_prev();
                            return true;
                        }
                        KeyCode::Enter => {
                            self.accept_completion();
                            return true;
                        }
                        KeyCode::Esc => {
                            self.dismiss_completions();
                            return true;
                        }
                        _ => {}
                    }
                }
                if key.code == KeyCode::Esc && self.query.editor.mode == EditorMode::Normal {
                    return false;
                }
                self.query
                    .event_handler
                    .on_key_event(key, &mut self.query.editor);
                // Re-evaluate the completion popup after content-modifying
                // keys in Insert mode; anything else dismisses it (cursor may
                // have moved away from the trigger word).
                match key.code {
                    KeyCode::Char(_) | KeyCode::Backspace => self.update_completions(),
                    _ => self.dismiss_completions(),
                }
                true
            }
            QueryPanel::Results => match key.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    let view_len = self.results_view_indices().len();
                    self.query.scroll_results_down(view_len);
                    true
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.query.scroll_results_up();
                    true
                }
                // UX-A: fast navigation — 20-row jumps, first/last row.
                KeyCode::Char('J') => {
                    let view_len = self.results_view_indices().len();
                    self.query.scroll_results_down_by(view_len, 20);
                    true
                }
                KeyCode::Char('K') => {
                    self.query.scroll_results_up_by(20);
                    true
                }
                KeyCode::Char('G') | KeyCode::End => {
                    let view_len = self.results_view_indices().len();
                    self.query.select_last_results_row(view_len);
                    true
                }
                KeyCode::Home => {
                    self.select_first_results_row();
                    true
                }
                // 2a: h/l now primarily move the cell cursor (panning follows
                // it — handled in the render layer, which is the only place
                // that knows how many columns fit).
                KeyCode::Left | KeyCode::Char('h') => {
                    self.query.sel_col = self.query.sel_col.saturating_sub(1);
                    true
                }
                KeyCode::Right | KeyCode::Char('l') => {
                    if let Some(Ok(ref res)) = self.query.results {
                        let max = res.columns.len().saturating_sub(1);
                        if self.query.sel_col < max {
                            self.query.sel_col += 1;
                        }
                    }
                    true
                }
                KeyCode::Char('0') => {
                    self.query.sel_col = 0;
                    true
                }
                KeyCode::Char('$') => {
                    if let Some(Ok(ref res)) = self.query.results {
                        self.query.sel_col = res.columns.len().saturating_sub(1);
                    }
                    true
                }
                KeyCode::PageDown | KeyCode::Char('n') => {
                    self.next_page();
                    true
                }
                KeyCode::PageUp | KeyCode::Char('N') => {
                    self.prev_page();
                    true
                }
                KeyCode::Enter => {
                    let view = self.results_view_indices();
                    if let Some(view_idx) = self.query.results_state.selected() {
                        self.query.row_detail = view.get(view_idx).copied();
                        self.query.row_detail_field = 0;
                    }
                    true
                }
                KeyCode::Char('f') => {
                    self.query.results_filter_buf = self.query.results_filter.clone();
                    self.query.results_filter_editing = true;
                    true
                }
                KeyCode::Char('o') => {
                    self.cycle_results_sort();
                    true
                }
                KeyCode::Char('v') => {
                    self.open_value_view_from_results();
                    true
                }
                KeyCode::Char('y') => {
                    self.copy_results_row();
                    true
                }
                KeyCode::Char('Y') => {
                    self.copy_results_cell();
                    true
                }
                KeyCode::Esc => false,
                _ => false,
            },
            QueryPanel::History => match key.code {
                KeyCode::Esc => {
                    // Close history panel, return to editor
                    self.query.focus = QueryPanel::Editor;
                    true
                }
                KeyCode::Char('/') => {
                    self.query.history_filter_buf = self.query.history_filter.clone();
                    self.query.history_filter_editing = true;
                    true
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    let view_len = self.history_view_indices().len();
                    self.query.scroll_history_down(view_len);
                    true
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    let view_len = self.history_view_indices().len();
                    self.query.scroll_history_up(view_len);
                    true
                }
                KeyCode::Enter => {
                    let view = self.history_view_indices();
                    if let Some(view_idx) = self.query.history_state.selected()
                        && let Some(&idx) = view.get(view_idx)
                        && let Some(entry) = self.query.history.get(idx)
                    {
                        self.query.editor = EditorState::new(Lines::from(entry.query.as_str()));
                        // Predictable landing spot (4c): Normal mode, cursor at
                        // 0,0, so `i` behaves the same after every load.
                        self.query.editor.mode = EditorMode::Normal;
                        self.query.editor.cursor = Index2::new(0, 0);
                        // Loading history content must not silently overwrite an
                        // unrelated saved query on the next Ctrl+S (B11).
                        self.loaded_saved_query_id = None;
                        self.loaded_saved_query_sql = None;
                        self.query.focus = QueryPanel::Editor;
                    }
                    true
                }
                _ => false,
            },
        }
    }

    // ─── Pagination ─────────────────────────────────────────────────────────────

    fn paginated_query(&mut self, page: usize) {
        if !self.query.paginatable {
            return;
        }
        let original_sql = self.query.original_sql.clone();
        if original_sql.is_empty() {
            return;
        }
        let page_size = self.query.page_size;
        let offset = page * page_size;
        let sql = format!("SELECT * FROM ({original_sql}) LIMIT {page_size} OFFSET {offset}");

        let db = match &self.db {
            Some(db) => db,
            None => return,
        };

        match db.execute_query(&sql) {
            Ok(res) => {
                let row_count = res.rows.len();
                match classify_page(page, row_count, page_size) {
                    PageOutcome::PastEnd { total_rows } => {
                        // Past the end (e.g. an exact multiple of page_size,
                        // B14): revert to the previous page's state instead
                        // of showing an empty grid.
                        self.query.is_last_page = true;
                        self.query.total_rows = Some(total_rows);
                        self.query.status = "End of results".to_string();
                    }
                    PageOutcome::Loaded {
                        is_last,
                        total_rows,
                    } => {
                        self.query.current_page = page;
                        self.query.is_last_page = is_last;
                        if let Some(total) = total_rows {
                            self.query.total_rows = Some(total);
                        }
                        let start = page * page_size + 1;
                        let end = page * page_size + row_count;
                        let status = match self.query.total_rows {
                            Some(total) => format!("rows {start}-{end} of {total}"),
                            None => format!("rows {start}-{end}"),
                        };
                        self.install_results(res);
                        self.query.status = status;
                    }
                }
            }
            Err(e) => {
                self.query.status = format!("Page error: {e}");
            }
        }
    }

    pub fn next_page(&mut self) {
        if !self.query.paginatable {
            // 4b: no-op feedback rather than silent nothing. Only the
            // transient footer (not `query.status`, which feeds the visible
            // Results title) carries this — it isn't part of the result set.
            self.set_status("pagination available for plain SELECT results only");
            return;
        }
        if page_nav_enabled(
            self.query.paginatable,
            self.query.is_last_page,
            self.query.current_page,
            true,
        ) {
            let next = self.query.current_page + 1;
            self.paginated_query(next);
        }
    }

    pub fn prev_page(&mut self) {
        if !self.query.paginatable {
            self.set_status("pagination available for plain SELECT results only");
            return;
        }
        if page_nav_enabled(
            self.query.paginatable,
            self.query.is_last_page,
            self.query.current_page,
            false,
        ) {
            let prev = self.query.current_page - 1;
            self.paginated_query(prev);
        }
    }

    // ─── Saved queries ───────────────────────────────────────────────────────────

    fn save_current_query(&mut self) {
        let sql = self.query.current_sql();
        let sql = sql.trim().to_string();
        if sql.is_empty() {
            self.query.status = "Nothing to save — editor is empty".to_string();
            return;
        }
        let db_path = self
            .db
            .as_ref()
            .map(|d| d.path.as_str())
            .unwrap_or("")
            .to_string();
        let store = match &self.store {
            Some(s) => s,
            None => {
                self.query.status = "Store unavailable".to_string();
                return;
            }
        };
        if let Some(id) = self.loaded_saved_query_id {
            match store.update_query(id, &sql) {
                Ok(_) => {
                    self.loaded_saved_query_sql = Some(sql);
                    self.query.status = "Query saved".to_string();
                }
                Err(e) => self.query.status = format!("Save failed: {e}"),
            }
        } else {
            let title = derive_query_title(&sql);
            match store.save_query(&title, &sql, &db_path) {
                Ok(id) => {
                    self.loaded_saved_query_id = Some(id);
                    self.loaded_saved_query_sql = Some(sql);
                    self.query.status = "Query saved".to_string();
                }
                Err(e) => self.query.status = format!("Save failed: {e}"),
            }
        }
    }

    fn open_saved_pane(&mut self) {
        let db_path = self
            .db
            .as_ref()
            .map(|d| d.path.as_str())
            .unwrap_or("")
            .to_string();
        let queries = match &self.store {
            Some(s) => s.list_saved_queries(&db_path).unwrap_or_default(),
            None => {
                self.query.status = "Store unavailable".to_string();
                return;
            }
        };
        self.query.saved_queries = queries;
        self.query.saved_pane_selected = 0;
        self.query.saved_pane_visible = true;
        self.query.saved_pane_editing = false;
        self.query.saved_pane_edit_buf = String::new();
        self.query.saved_pane_delete_confirm = false;
    }

    fn handle_saved_pane(&mut self, key: KeyEvent) -> bool {
        // When editing title inline
        if self.query.saved_pane_editing {
            match key.code {
                KeyCode::Esc => {
                    self.query.saved_pane_editing = false;
                    self.query.saved_pane_edit_buf = String::new();
                }
                KeyCode::Enter => {
                    let new_title = self.query.saved_pane_edit_buf.clone();
                    let new_title = new_title.trim().to_string();
                    if !new_title.is_empty() {
                        if let Some(sq) =
                            self.query.saved_queries.get(self.query.saved_pane_selected)
                        {
                            let id = sq.id;
                            if let Some(store) = &self.store {
                                let _ = store.update_query_title(id, &new_title);
                            }
                        }
                        // Refresh list
                        let db_path = self
                            .db
                            .as_ref()
                            .map(|d| d.path.as_str())
                            .unwrap_or("")
                            .to_string();
                        if let Some(store) = &self.store {
                            self.query.saved_queries =
                                store.list_saved_queries(&db_path).unwrap_or_default();
                        }
                    }
                    self.query.saved_pane_editing = false;
                    self.query.saved_pane_edit_buf = String::new();
                }
                KeyCode::Backspace => {
                    self.query.saved_pane_edit_buf.pop();
                }
                KeyCode::Char(c) => {
                    self.query.saved_pane_edit_buf.push(c);
                }
                _ => {}
            }
            return true;
        }

        // Delete confirm state
        if self.query.saved_pane_delete_confirm {
            match key.code {
                KeyCode::Char('d') => {
                    // Confirmed — delete
                    if let Some(sq) = self.query.saved_queries.get(self.query.saved_pane_selected) {
                        let id = sq.id;
                        if let Some(store) = &self.store {
                            let _ = store.delete_query(id);
                        }
                    }
                    let db_path = self
                        .db
                        .as_ref()
                        .map(|d| d.path.as_str())
                        .unwrap_or("")
                        .to_string();
                    if let Some(store) = &self.store {
                        self.query.saved_queries =
                            store.list_saved_queries(&db_path).unwrap_or_default();
                    }
                    let len = self.query.saved_queries.len();
                    if self.query.saved_pane_selected >= len && len > 0 {
                        self.query.saved_pane_selected = len - 1;
                    }
                    self.query.saved_pane_delete_confirm = false;
                }
                KeyCode::Esc => {
                    self.query.saved_pane_delete_confirm = false;
                }
                _ => {}
            }
            return true;
        }

        match key.code {
            KeyCode::Esc => {
                self.query.saved_pane_visible = false;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let len = self.query.saved_queries.len();
                if len > 0 && self.query.saved_pane_selected + 1 < len {
                    self.query.saved_pane_selected += 1;
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if self.query.saved_pane_selected > 0 {
                    self.query.saved_pane_selected -= 1;
                }
            }
            KeyCode::Enter => {
                if let Some(sq) = self.query.saved_queries.get(self.query.saved_pane_selected) {
                    let sql = sq.sql.clone();
                    let id = sq.id;
                    self.query.editor = EditorState::new(Lines::from(sql.as_str()));
                    // Predictable landing spot (4c): Normal mode, cursor at 0,0.
                    self.query.editor.mode = EditorMode::Normal;
                    self.query.editor.cursor = Index2::new(0, 0);
                    self.loaded_saved_query_id = Some(id);
                    // Snapshot for the dirty `*` indicator (4c).
                    self.loaded_saved_query_sql = Some(sql);
                    if let Some(store) = &self.store {
                        let _ = store.update_query_last_run(id);
                    }
                    self.query.saved_pane_visible = false;
                    self.query.focus = QueryPanel::Editor;
                }
            }
            KeyCode::Char('e') => {
                // Start editing title
                if let Some(sq) = self.query.saved_queries.get(self.query.saved_pane_selected) {
                    self.query.saved_pane_edit_buf = sq.title.clone();
                    self.query.saved_pane_editing = true;
                }
            }
            KeyCode::Char('d') if !self.query.saved_queries.is_empty() => {
                self.query.saved_pane_delete_confirm = true;
            }
            _ => {}
        }
        true
    }

    // ─── Filter + sort (2c) ───────────────────────────────────────────────────

    /// Row indices (into the loaded page) that pass `results_filter`,
    /// stable-sorted by `results_sort` if set. `results_state.selected()`
    /// indexes into *this* view, not directly into `results.rows` — recomputed
    /// on demand rather than cached, since a loaded page is small (at most a
    /// few thousand rows).
    fn results_view_indices(&self) -> Vec<usize> {
        match &self.query.results {
            Some(Ok(res)) => crate::types::filtered_sorted_row_indices(
                &res.rows,
                &self.query.results_filter,
                self.query.results_sort,
            ),
            _ => vec![],
        }
    }

    /// Map the current view-index selection to the underlying row index.
    fn current_view_row_index(&self) -> Option<usize> {
        let view = self.results_view_indices();
        let view_idx = self.query.results_state.selected()?;
        view.get(view_idx).copied()
    }

    /// Select row 0 of the current filtered/sorted view (3) if it's
    /// non-empty — called after a filter or sort change resets the selection
    /// to `None`. Visible to `app::mod` (`commit_filter_editing`).
    pub(super) fn select_first_results_row(&mut self) {
        if !self.results_view_indices().is_empty() {
            self.query.results_state.select(Some(0));
        }
    }

    // ─── History search (`/`) ─────────────────────────────────────────────────

    /// Row indices into `query.history` that pass `history_filter` — same
    /// view-index pattern as `results_view_indices`, just computed directly
    /// from `QueryState` since both the source list and the filter live there.
    fn history_view_indices(&self) -> Vec<usize> {
        filter_history_indices(&self.query.history, &self.query.history_filter)
    }

    /// Select row 0 of the current filtered History view if it's non-empty —
    /// called after every change to `history_filter_buf` while editing, and
    /// from `commit_filter_editing` on focus-out. Mirrors
    /// `select_first_results_row`.
    pub(super) fn select_first_history_row(&mut self) {
        if !self.history_view_indices().is_empty() {
            self.query.history_state.select(Some(0));
        }
    }

    /// `o` in Results: client-sort the loaded page by the current column
    /// (`sel_col`), cycling asc -> desc -> none.
    fn cycle_results_sort(&mut self) {
        let current_dir = match self.query.results_sort {
            Some((c, d)) if c == self.query.sel_col => Some(d),
            _ => None,
        };
        self.query.results_sort = SortDir::cycle(current_dir).map(|d| (self.query.sel_col, d));
        self.query.results_state.select(None);
        self.select_first_results_row();
    }

    // ─── Clipboard (1b) ───────────────────────────────────────────────────────

    /// `y` in Results: copy the selected row as TSV.
    fn copy_results_row(&mut self) {
        let Some(row_idx) = self.current_view_row_index() else {
            self.query.status = "No row selected".to_string();
            self.set_status("No row selected");
            return;
        };
        let Some(Ok(res)) = &self.query.results else {
            return;
        };
        let Some(row) = res.rows.get(row_idx) else {
            return;
        };
        let tsv = crate::export::row_to_tsv(row);
        self.copy_to_clipboard(&tsv);
    }

    /// `Y` in Results: copy the true current cell (2a's `sel_col`).
    fn copy_results_cell(&mut self) {
        let Some(row_idx) = self.current_view_row_index() else {
            self.query.status = "No row selected".to_string();
            self.set_status("No row selected");
            return;
        };
        let Some(Ok(res)) = &self.query.results else {
            return;
        };
        let Some(row) = res.rows.get(row_idx) else {
            return;
        };
        let Some(cell) = row.get(self.query.sel_col) else {
            return;
        };
        let text = if matches!(cell, CellValue::Null) {
            String::new()
        } else {
            cell.display().into_owned()
        };
        self.copy_to_clipboard(&text);
    }

    // ─── Value View (2b) ──────────────────────────────────────────────────────

    /// `v` on the Results grid: open Value View for the current cell
    /// directly, skipping Row Detail.
    fn open_value_view_from_results(&mut self) {
        let Some(row_idx) = self.current_view_row_index() else {
            self.query.status = "No row selected".to_string();
            return;
        };
        let Some(Ok(res)) = &self.query.results else {
            return;
        };
        let Some(row) = res.rows.get(row_idx) else {
            return;
        };
        let Some(cell) = row.get(self.query.sel_col) else {
            return;
        };
        let value = cell.clone();
        let col_idx = self.query.sel_col;
        let absolute_row = self.query.current_page * self.query.page_size + row_idx;
        self.value_view = ValueView {
            visible: true,
            value,
            scroll: 0,
            source: super::ValueViewSource::QueryRow {
                row_idx: absolute_row,
                col_idx,
            },
        };
    }

    /// `Ctrl+Y` in Results: copy the entire result set as TSV with a header
    /// row. Re-runs `original_sql` unwrapped and streams it — never
    /// materializes more than one row at a time — when `paginatable`;
    /// otherwise copies the in-memory page and says so in the status.
    fn copy_all_results(&mut self) {
        if self.query.paginatable && !self.query.original_sql.is_empty() {
            let db = match &self.db {
                Some(db) => db,
                None => {
                    self.query.status = "No database open".to_string();
                    self.set_status("No database open");
                    return;
                }
            };
            let mut out = String::new();
            // (B5) Esc/Ctrl+C during this synchronous streaming copy
            // interrupts it, same as run_query/ANALYZE/COUNT — copy-all
            // previously ran unguarded.
            let result = {
                let _interrupt_guard = crate::db::QueryInterruptGuard::new(&db.conn);
                db.stream_query(&self.query.original_sql, |event| {
                    match event {
                        crate::db::StreamEvent::Header(cols) => {
                            out.push_str(&cols.join("\t"));
                            out.push('\n');
                        }
                        crate::db::StreamEvent::Row(row) => {
                            out.push_str(&crate::export::row_to_tsv(row));
                            out.push('\n');
                        }
                    }
                    Ok(())
                })
            };
            match result {
                Ok(count) => {
                    if self.copy_to_clipboard(&out) {
                        let msg = format!(
                            "Copied {count} row{} to clipboard",
                            if count == 1 { "" } else { "s" }
                        );
                        self.query.status = msg.clone();
                        self.set_status(msg);
                    }
                }
                Err(e) => {
                    let msg = if crate::db::is_interrupt_error(&e) {
                        "Copy cancelled".to_string()
                    } else {
                        format!("Copy failed: {e}")
                    };
                    self.query.status = msg.clone();
                    self.set_status(msg);
                }
            }
        } else {
            match &self.query.results {
                Some(Ok(res)) => {
                    let tsv = crate::export::result_to_tsv(res);
                    let count = res.rows.len();
                    if self.copy_to_clipboard(&tsv) {
                        let msg = format!(
                            "Copied {count} row{} (current page only) to clipboard",
                            if count == 1 { "" } else { "s" }
                        );
                        self.query.status = msg.clone();
                        self.set_status(msg);
                    }
                }
                _ => {
                    self.query.status = "No results to copy".to_string();
                    self.set_status("No results to copy");
                }
            }
        }
    }

    // ─── Autocomplete (4a) ────────────────────────────────────────────────────

    /// Cap on completion candidates — filtering hundreds of tables on every
    /// keystroke must stay cheap.
    const COMPLETION_CAP: usize = 50;

    fn dismiss_completions(&mut self) {
        self.query.completion_active = false;
        self.query.completions.clear();
        self.query.completion_selected = 0;
        self.query.completion_partial.clear();
        self.query.completion_total = 0;
    }

    fn completion_next(&mut self) {
        let len = self.query.completions.len();
        if len > 0 {
            self.query.completion_selected = (self.query.completion_selected + 1) % len;
        }
    }

    fn completion_prev(&mut self) {
        let len = self.query.completions.len();
        if len > 0 {
            self.query.completion_selected = (self.query.completion_selected + len - 1) % len;
        }
    }

    /// Recompute the completion list from the word under the cursor. Bare
    /// words >= 2 chars match table/view names and SQL keywords by
    /// case-insensitive prefix; `table.partial` matches that table's columns
    /// (partial may be empty right after the dot). Insert mode only.
    fn update_completions(&mut self) {
        if self.query.editor.mode != EditorMode::Insert {
            self.dismiss_completions();
            return;
        }
        let (partial, dot_table) = self.query.word_before_cursor();
        let partial_lower = partial.to_lowercase();

        // Full match list computed before the `COMPLETION_CAP` truncation
        // (10c) — cheap (candidate sets are small), and lets the popup show
        // a truthful position/total indicator instead of silently hiding the
        // rest.
        let all_candidates: Vec<CompletionItem> = if let Some(table) = dot_table {
            match self.columns_for_completion(&table) {
                Some(cols) => cols
                    .iter()
                    .filter(|c| {
                        partial_lower.is_empty() || c.to_lowercase().starts_with(&partial_lower)
                    })
                    .map(|c| CompletionItem {
                        label: c.clone(),
                        kind: CompletionKind::Column,
                    })
                    .collect(),
                None => vec![],
            }
        } else {
            if partial.chars().count() < 2 {
                self.dismiss_completions();
                return;
            }
            self.query
                .schema_names
                .iter()
                .filter(|item| item.label.to_lowercase().starts_with(&partial_lower))
                // Don't offer the word the user has already fully typed.
                .filter(|item| !item.label.eq_ignore_ascii_case(&partial))
                .cloned()
                .collect()
        };

        if all_candidates.is_empty() {
            self.dismiss_completions();
        } else {
            self.query.completion_total = all_candidates.len();
            self.query.completion_partial = partial;
            self.query.completions = all_candidates
                .into_iter()
                .take(Self::COMPLETION_CAP)
                .collect();
            self.query.completion_selected = 0;
            self.query.completion_active = true;
        }
    }

    /// Columns of `table` (case-insensitive lookup against known tables and
    /// views), fetched from the DB on first use and cached until the next
    /// `reload_tables()`.
    fn columns_for_completion(&mut self, table: &str) -> Option<Vec<String>> {
        let actual = self
            .explore
            .tables
            .iter()
            .chain(self.explore.views.iter())
            .find(|t| t.name.eq_ignore_ascii_case(table))?
            .name
            .clone();
        if !self.column_cache.contains_key(&actual) {
            let cols: Vec<String> = self
                .db
                .as_ref()?
                .get_columns(&actual)
                .ok()?
                .into_iter()
                .map(|c| c.name)
                .collect();
            self.column_cache.insert(actual.clone(), cols);
        }
        self.column_cache.get(&actual).cloned()
    }

    /// Replace the partial word before the cursor with the selected
    /// completion. The replacement is fed through edtui's own event handler
    /// (Backspace x n, then the label's chars) rather than mutating `lines`
    /// directly — keeps cursor, undo, and any internal state consistent.
    fn accept_completion(&mut self) {
        let Some(item) = self
            .query
            .completions
            .get(self.query.completion_selected)
            .cloned()
        else {
            self.dismiss_completions();
            return;
        };
        let (partial, _) = self.query.word_before_cursor();
        for _ in 0..partial.chars().count() {
            self.query.event_handler.on_key_event(
                KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
                &mut self.query.editor,
            );
        }
        for c in item.label.chars() {
            self.query.event_handler.on_key_event(
                KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
                &mut self.query.editor,
            );
        }
        self.dismiss_completions();
    }

    // ─── Export dialog (1c) ───────────────────────────────────────────────────

    /// `Ctrl+E` in Query: open the export dialog instead of writing
    /// immediately (B4).
    fn open_export_dialog(&mut self) {
        if !matches!(self.query.results, Some(Ok(_))) {
            self.query.status = "No results to export".to_string();
            return;
        }
        let source = if self.query.paginatable && !self.query.original_sql.is_empty() {
            ExportSource::StreamQuery(self.query.original_sql.clone())
        } else {
            ExportSource::InMemory
        };
        let ts = Local::now().format("%Y%m%d_%H%M%S").to_string();
        let filename = format!("sqex_export_{ts}.{}", ExportFormat::Csv.extension());
        let cursor = filename.chars().count();
        self.export_dialog = super::ExportDialog {
            visible: true,
            format: ExportFormat::Csv,
            filename,
            cursor,
            source,
            confirm_overwrite: false,
        };
    }
}

#[cfg(test)]
mod tests {
    //! Pure pagination-state math, tested without a TUI harness.

    use super::{
        PageOutcome, classify_page, derive_query_title, filter_history_indices, page_nav_enabled,
        strip_trailing_semicolons,
    };
    use crate::types::HistoryEntry;

    fn entry(query: &str) -> HistoryEntry {
        HistoryEntry {
            query: query.to_string(),
            timestamp: "2026-07-06 12:00:00".to_string(),
            success: true,
        }
    }

    #[test]
    fn filter_history_indices_empty_filter_matches_everything() {
        let history = vec![entry("SELECT 1"), entry("DELETE FROM t")];
        assert_eq!(filter_history_indices(&history, ""), vec![0, 1]);
        assert_eq!(filter_history_indices(&history, "   "), vec![0, 1]);
    }

    #[test]
    fn filter_history_indices_matches_case_insensitive_substring() {
        let history = vec![
            entry("SELECT * FROM users"),
            entry("delete from logs"),
            entry("SELECT id FROM orders"),
        ];
        assert_eq!(filter_history_indices(&history, "select"), vec![0, 2]);
        assert_eq!(filter_history_indices(&history, "FROM"), vec![0, 1, 2]);
        assert_eq!(filter_history_indices(&history, "DELETE"), vec![1]);
    }

    #[test]
    fn filter_history_indices_no_match_is_empty() {
        let history = vec![entry("SELECT 1")];
        assert!(filter_history_indices(&history, "nonexistent").is_empty());
    }

    #[test]
    fn filter_history_indices_preserves_original_order() {
        let history = vec![entry("aaa"), entry("bbb aaa"), entry("ccc")];
        assert_eq!(filter_history_indices(&history, "aaa"), vec![0, 1]);
    }

    #[test]
    fn derive_query_title_falls_back_on_empty_sql() {
        assert_eq!(derive_query_title(""), "New Query");
        assert_eq!(derive_query_title("   \n  \n"), "New Query");
    }

    #[test]
    fn derive_query_title_short_sql_used_verbatim() {
        assert_eq!(derive_query_title("SELECT 1"), "SELECT 1");
    }

    #[test]
    fn derive_query_title_uses_only_the_first_line() {
        assert_eq!(
            derive_query_title("SELECT *\nFROM foo\nWHERE x = 1"),
            "SELECT *"
        );
    }

    #[test]
    fn derive_query_title_collapses_leading_whitespace_and_internal_runs() {
        assert_eq!(
            derive_query_title("   SELECT   *   FROM   foo  "),
            "SELECT * FROM foo"
        );
    }

    #[test]
    fn derive_query_title_truncates_long_first_line() {
        let sql = format!("SELECT {}", "a".repeat(60));
        let title = derive_query_title(&sql);
        assert_eq!(title.chars().count(), 40);
        assert!(title.ends_with("..."));
    }

    #[test]
    fn strip_trailing_semicolons_leaves_plain_sql_untouched() {
        assert_eq!(strip_trailing_semicolons("SELECT 1"), "SELECT 1");
    }

    #[test]
    fn strip_trailing_semicolons_strips_single_trailing_semicolon() {
        assert_eq!(strip_trailing_semicolons("SELECT 1;"), "SELECT 1");
    }

    #[test]
    fn strip_trailing_semicolons_strips_repeats_and_whitespace() {
        assert_eq!(strip_trailing_semicolons("SELECT 1 ; ; "), "SELECT 1");
    }

    #[test]
    fn strip_trailing_semicolons_never_touches_interior_semicolons() {
        // Only the trailing run is stripped — a semicolon that's part of the
        // statement itself (however unusual) must survive.
        assert_eq!(strip_trailing_semicolons("SELECT ';' ;"), "SELECT ';'");
    }

    #[test]
    fn word_before_cursor_extracts_bare_word_and_dot_table() {
        use edtui::{EditorState, Index2, Lines};
        let mut qs = super::QueryState {
            editor: EditorState::new(Lines::from("SELECT * FROM use")),
            ..Default::default()
        };
        qs.editor.cursor = Index2::new(0, 17);
        assert_eq!(qs.word_before_cursor(), ("use".to_string(), None));

        qs.editor = EditorState::new(Lines::from("SELECT users.na"));
        qs.editor.cursor = Index2::new(0, 15);
        assert_eq!(
            qs.word_before_cursor(),
            ("na".to_string(), Some("users".to_string()))
        );

        // Right after the dot: empty partial, table still detected.
        qs.editor = EditorState::new(Lines::from("SELECT users."));
        qs.editor.cursor = Index2::new(0, 13);
        assert_eq!(
            qs.word_before_cursor(),
            (String::new(), Some("users".to_string()))
        );

        // Mid-whitespace: no word.
        qs.editor = EditorState::new(Lines::from("SELECT "));
        qs.editor.cursor = Index2::new(0, 7);
        assert_eq!(qs.word_before_cursor(), (String::new(), None));
    }

    #[test]
    fn partial_last_page_is_detected_immediately() {
        let outcome = classify_page(1, 40, 200);
        assert_eq!(
            outcome,
            PageOutcome::Loaded {
                is_last: true,
                total_rows: Some(240),
            }
        );
    }

    #[test]
    fn full_page_is_not_assumed_last() {
        let outcome = classify_page(0, 200, 200);
        assert_eq!(
            outcome,
            PageOutcome::Loaded {
                is_last: false,
                total_rows: None,
            }
        );
    }

    #[test]
    fn exact_multiple_edge_reverts_to_previous_page() {
        // 400 total rows, page_size 200: page 0 and page 1 both return exactly
        // 200 rows (neither looks "last" yet); page 2 comes back empty.
        let p0 = classify_page(0, 200, 200);
        assert_eq!(
            p0,
            PageOutcome::Loaded {
                is_last: false,
                total_rows: None,
            }
        );
        let p1 = classify_page(1, 200, 200);
        assert_eq!(
            p1,
            PageOutcome::Loaded {
                is_last: false,
                total_rows: None,
            }
        );
        let p2 = classify_page(2, 0, 200);
        assert_eq!(p2, PageOutcome::PastEnd { total_rows: 400 });
    }

    #[test]
    fn empty_first_page_is_not_the_revert_case() {
        // page == 0 with zero rows is a genuinely empty result set, not a
        // past-the-end probe — must not hit the revert branch.
        let outcome = classify_page(0, 0, 200);
        assert_eq!(
            outcome,
            PageOutcome::Loaded {
                is_last: true,
                total_rows: Some(0),
            }
        );
    }

    #[test]
    fn pagination_disabled_when_not_paginatable() {
        assert!(!page_nav_enabled(false, false, 5, true));
        assert!(!page_nav_enabled(false, false, 5, false));
    }

    #[test]
    fn pagination_gated_on_last_page_and_current_page() {
        assert!(page_nav_enabled(true, false, 0, true));
        assert!(!page_nav_enabled(true, true, 0, true));
        assert!(!page_nav_enabled(true, false, 0, false));
        assert!(page_nav_enabled(true, false, 1, false));
    }
}
