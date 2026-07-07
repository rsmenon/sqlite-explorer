use chrono::Local;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::widgets::{ListState, TableState};

use crate::export::ExportFormat;
use crate::types::{
    CellValue, ColumnInfo, ColumnStats, ForeignKey, IndexInfo, PragmaInfo, PreviewFilter,
    QueryResult, SortDir, TableInfo, TableStats,
};

use super::{
    App, ConfirmAction, ConfirmDialog, ExportDialog, ExportSource, Focus, PendingWork, Tab,
    ValueView,
};

// ─── Explore enums ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExplorePanel {
    Sidebar,
    Detail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RightTab {
    Columns,
    Preview,
    Indexes,
    Ddl,
    Stats,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarSection {
    Pragmas,
    Tables,
    Views,
    Triggers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarItem {
    SectionHeader(SidebarSection),
    Pragma(usize),
    Table(usize),
    View(usize),
    Trigger(usize),
}

// ─── ExploreState ─────────────────────────────────────────────────────────────

pub struct ExploreState {
    // Data
    pub pragmas: Vec<PragmaInfo>,
    pub tables: Vec<TableInfo>,
    pub views: Vec<TableInfo>,

    // Sidebar
    pub sidebar_items: Vec<SidebarItem>,
    /// Parallel to `sidebar_items` (same length, same order): `Some(column)`
    /// when a search matched this table/view only via one of its columns
    /// (8) — rendered as a dim `· col: <column>` suffix; `None` for a
    /// name-only match, a non-searchable item (section header, pragma,
    /// trigger), or when no search is active.
    pub sidebar_match_column: Vec<Option<String>>,
    pub list_state: ListState,

    // Search
    pub search: String,
    pub search_mode: bool,

    // Sidebar data
    pub triggers: Vec<String>,

    // Collapse state
    pub pragmas_collapsed: bool,
    pub tables_collapsed: bool,
    pub views_collapsed: bool,
    pub triggers_collapsed: bool,

    // Focus
    pub focus: ExplorePanel,

    // Right panel
    pub right_tab: RightTab,
    pub columns: Vec<ColumnInfo>,
    pub preview: Option<QueryResult>,
    /// Set instead of silently swallowing a preview load failure (B2) — e.g.
    /// a view referencing a dropped table. `preview` is still set to an empty
    /// `QueryResult` in that case (keeps downstream code, which only ever
    /// checks `preview.is_some()`, simple); the renderer shows this message
    /// instead of the grid/"Empty table" text whenever it's `Some`. Cleared
    /// on every successful preview load and whenever the sidebar selection
    /// changes (`load_selected_item`).
    pub preview_error: Option<String>,
    /// Bumped every time `preview` is replaced or cleared — the cache key
    /// for the Preview grid's column-width cache (6b). Every site that
    /// reassigns `preview` bumps this alongside it (see `reload_preview_filtered`,
    /// `load_selected_item_light`, `load_selected_item_heavy`).
    pub preview_gen: u64,
    /// Column-width cache for the Preview grid (6b) — same `(gen,
    /// grid_width, x_offset)` -> output shape as `QueryState::results_width_cache`.
    pub preview_width_cache: crate::ui::ColumnWidthCache,
    pub row_count: Option<u64>,
    /// True if `row_count` came from a real `COUNT(*)` (the `#` key), false if
    /// it's a tiered estimate from `row_count_estimate`.
    pub row_count_exact: bool,
    pub col_state: TableState,
    pub preview_state: TableState,
    /// Leftmost visible column (panning offset) — kept in sync with
    /// `preview_sel_col` by the render layer (column visibility is a
    /// terminal-width-dependent layout fact only render can compute).
    pub preview_x: usize,
    /// The current-cell cursor column (2a). `h/l`/`0`/`$` move this; `Y`/`v`/`g`
    /// act on it.
    pub preview_sel_col: usize,
    pub row_detail: Option<usize>,
    /// Field (column) selected within the Row Detail popup (2b).
    pub row_detail_field: usize,

    // ── Preview filter + sort (2c, 2d) ────────────────────────────────────────
    pub preview_filter: PreviewFilter,
    pub preview_filter_editing: bool,
    pub preview_filter_buf: String,
    pub preview_sort: Option<(String, SortDir)>,

    // Storage / analysis stats for the selected table
    pub table_stats: Option<TableStats>,

    // Lazy-loaded detail data
    pub indexes: Vec<IndexInfo>,
    pub indexes_loaded: bool,
    pub foreign_keys: Vec<ForeignKey>,
    pub ddl: Option<String>,
    pub ddl_loaded: bool,
    pub column_stats: Vec<ColumnStats>,
    pub column_stats_loaded: bool,
    pub column_stats_time: Option<String>,

    // ── FK jump-back stack (UX-B) ───────────────────────────────────────────
    /// Snapshots pushed by `App::follow_fk_from_columns`/
    /// `follow_fk_from_preview_cell` just before a successful jump, popped by
    /// `Backspace` (`App::nav_back`) to return to where the jump started.
    /// Capped at `NAV_STACK_CAP` — oldest dropped once full.
    pub nav_stack: Vec<NavSnapshot>,
}

impl Default for ExploreState {
    fn default() -> Self {
        Self {
            pragmas: vec![],
            tables: vec![],
            views: vec![],
            triggers: vec![],
            sidebar_items: vec![],
            sidebar_match_column: vec![],
            list_state: ListState::default(),
            search: String::new(),
            search_mode: false,
            pragmas_collapsed: false,
            tables_collapsed: false,
            views_collapsed: false,
            triggers_collapsed: false,
            focus: ExplorePanel::Sidebar,
            right_tab: RightTab::Columns,
            columns: vec![],
            preview: None,
            preview_error: None,
            preview_gen: 0,
            preview_width_cache: None,
            row_count: None,
            row_count_exact: false,
            col_state: TableState::default(),
            preview_state: TableState::default(),
            preview_x: 0,
            preview_sel_col: 0,
            row_detail: None,
            row_detail_field: 0,
            preview_filter: PreviewFilter::None,
            preview_filter_editing: false,
            preview_filter_buf: String::new(),
            preview_sort: None,
            table_stats: None,
            indexes: vec![],
            indexes_loaded: false,
            foreign_keys: vec![],
            ddl: None,
            ddl_loaded: false,
            column_stats: vec![],
            column_stats_loaded: false,
            column_stats_time: None,
            nav_stack: vec![],
        }
    }
}

/// Cap on `ExploreState::nav_stack` (UX-B) — following many FK jumps in a
/// row can't grow the back-stack unbounded; the oldest snapshot is dropped
/// once full.
const NAV_STACK_CAP: usize = 32;

/// A snapshot of "where we were" just before following an FK jump (UX-B),
/// captured by `App::current_nav_snapshot` and restored by `App::nav_back`.
#[derive(Debug, Clone)]
pub struct NavSnapshot {
    pub object_name: String,
    pub right_tab: RightTab,
    pub preview_filter: PreviewFilter,
    pub preview_sort: Option<(String, SortDir)>,
}

impl ExploreState {
    /// Rebuild the sidebar's filtered/collapsed item list from the current
    /// search text. `column_cache` (populated by `App::ensure_search_columns_loaded`,
    /// (8) — this method has no DB access of its own) maps table/view name to
    /// its column names; a table/view whose name doesn't match the search but
    /// has a matching column is still included, with `sidebar_match_column`
    /// recording which column matched (rendered as a dim suffix). Pragmas and
    /// triggers have no columns, so they stay name-only matches.
    pub fn rebuild_sidebar(
        &mut self,
        column_cache: &std::collections::HashMap<String, Vec<String>>,
    ) {
        let q = self.search.to_lowercase();
        self.sidebar_items.clear();
        self.sidebar_match_column.clear();

        // `Some(None)` = included, no column-match suffix (name match, or no
        // search active). `Some(Some(col))` = included via a column-only
        // match. `None` = excluded.
        let match_kind = |name: &str| -> Option<Option<String>> {
            if q.is_empty() || name.to_lowercase().contains(&q) {
                return Some(None);
            }
            column_cache
                .get(name)
                .and_then(|cols| cols.iter().find(|c| c.to_lowercase().contains(&q)))
                .cloned()
                .map(Some)
        };

        // Order: Tables → Views → Pragmas
        let filtered_tables: Vec<(usize, Option<String>)> = self
            .tables
            .iter()
            .enumerate()
            .filter_map(|(i, t)| match_kind(&t.name).map(|suffix| (i, suffix)))
            .collect();
        if !filtered_tables.is_empty() || (q.is_empty() && !self.tables.is_empty()) {
            self.sidebar_items
                .push(SidebarItem::SectionHeader(SidebarSection::Tables));
            self.sidebar_match_column.push(None);
            if !self.tables_collapsed {
                for (idx, suffix) in filtered_tables {
                    self.sidebar_items.push(SidebarItem::Table(idx));
                    self.sidebar_match_column.push(suffix);
                }
            }
        }

        let filtered_views: Vec<(usize, Option<String>)> = self
            .views
            .iter()
            .enumerate()
            .filter_map(|(i, v)| match_kind(&v.name).map(|suffix| (i, suffix)))
            .collect();
        if !filtered_views.is_empty() || (q.is_empty() && !self.views.is_empty()) {
            self.sidebar_items
                .push(SidebarItem::SectionHeader(SidebarSection::Views));
            self.sidebar_match_column.push(None);
            if !self.views_collapsed {
                for (idx, suffix) in filtered_views {
                    self.sidebar_items.push(SidebarItem::View(idx));
                    self.sidebar_match_column.push(suffix);
                }
            }
        }

        // Triggers section — only shown when at least one trigger exists
        let filtered_triggers: Vec<usize> = self
            .triggers
            .iter()
            .enumerate()
            .filter(|(_, name)| q.is_empty() || name.to_lowercase().contains(&q))
            .map(|(i, _)| i)
            .collect();
        if !filtered_triggers.is_empty() || (q.is_empty() && !self.triggers.is_empty()) {
            self.sidebar_items
                .push(SidebarItem::SectionHeader(SidebarSection::Triggers));
            self.sidebar_match_column.push(None);
            if !self.triggers_collapsed {
                for idx in filtered_triggers {
                    self.sidebar_items.push(SidebarItem::Trigger(idx));
                    self.sidebar_match_column.push(None);
                }
            }
        }

        let filtered_pragmas: Vec<usize> = self
            .pragmas
            .iter()
            .enumerate()
            .filter(|(_, p)| q.is_empty() || p.name.to_lowercase().contains(&q))
            .map(|(i, _)| i)
            .collect();
        if !filtered_pragmas.is_empty() || (q.is_empty() && !self.pragmas.is_empty()) {
            self.sidebar_items
                .push(SidebarItem::SectionHeader(SidebarSection::Pragmas));
            self.sidebar_match_column.push(None);
            if !self.pragmas_collapsed {
                for idx in filtered_pragmas {
                    self.sidebar_items.push(SidebarItem::Pragma(idx));
                    self.sidebar_match_column.push(None);
                }
            }
        }

        self.clamp_selection();
    }

    pub fn clamp_selection(&mut self) {
        if self.sidebar_items.is_empty() {
            self.list_state.select(None);
            return;
        }
        match self.list_state.selected() {
            None => {
                self.list_state.select(Some(0));
            }
            Some(sel) => {
                if sel >= self.sidebar_items.len() {
                    self.list_state.select(Some(self.sidebar_items.len() - 1));
                }
            }
        }
    }

    pub fn selected_sidebar_item(&self) -> Option<&SidebarItem> {
        self.list_state
            .selected()
            .and_then(|i| self.sidebar_items.get(i))
    }

    pub fn select_next(&mut self) {
        let skip_from = match self.list_state.selected() {
            Some(i) => i + 1,
            None => 0,
        };
        if let Some((i, _)) = self.sidebar_items.iter().enumerate().nth(skip_from) {
            self.list_state.select(Some(i));
        }
    }

    pub fn select_prev(&mut self) {
        let current = self.list_state.selected().unwrap_or(0);
        if current > 0 {
            self.list_state.select(Some(current - 1));
        }
    }

    pub fn scroll_col_down(&mut self) {
        let len = self.columns.len();
        if len == 0 {
            return;
        }
        let next = match self.col_state.selected() {
            Some(i) => (i + 1).min(len - 1),
            None => 0,
        };
        self.col_state.select(Some(next));
    }

    pub fn scroll_col_up(&mut self) {
        let len = self.columns.len();
        if len == 0 {
            return;
        }
        let prev = match self.col_state.selected() {
            Some(0) | None => 0,
            Some(i) => i - 1,
        };
        self.col_state.select(Some(prev));
    }

    pub fn scroll_preview_down(&mut self) {
        self.scroll_preview_down_by(1);
    }

    /// `J` (UX-A): jump `delta` rows down at once, clamped to the last row.
    pub fn scroll_preview_down_by(&mut self, delta: usize) {
        if let Some(ref res) = self.preview {
            let len = res.rows.len();
            if len == 0 {
                return;
            }
            let next = match self.preview_state.selected() {
                Some(i) => (i + delta).min(len - 1),
                None => 0,
            };
            self.preview_state.select(Some(next));
        }
    }

    pub fn scroll_preview_up(&mut self) {
        self.scroll_preview_up_by(1);
    }

    /// `K` (UX-A): jump `delta` rows up at once, clamped to row 0.
    pub fn scroll_preview_up_by(&mut self, delta: usize) {
        if self.preview.is_some() {
            let prev = match self.preview_state.selected() {
                Some(i) => i.saturating_sub(delta),
                None => 0,
            };
            self.preview_state.select(Some(prev));
        }
    }

    /// After (re)loading `preview`, select row 0 if it has any rows (3) —
    /// leaves the `None` selection (always set first by callers) alone when
    /// the preview is empty.
    pub fn select_first_preview_row(&mut self) {
        if self.preview.as_ref().is_some_and(|p| !p.rows.is_empty()) {
            self.preview_state.select(Some(0));
        }
    }

    /// `G`/`End` (UX-A): jump to the last row of the preview.
    pub fn select_last_preview_row(&mut self) {
        if let Some(ref res) = self.preview {
            let len = res.rows.len();
            if len > 0 {
                self.preview_state.select(Some(len - 1));
            }
        }
    }

    /// Push an FK jump-back snapshot (UX-B), dropping the oldest entry once
    /// `NAV_STACK_CAP` is reached.
    pub fn push_nav_snapshot(&mut self, snapshot: NavSnapshot) {
        if self.nav_stack.len() >= NAV_STACK_CAP {
            self.nav_stack.remove(0);
        }
        self.nav_stack.push(snapshot);
    }
}

// ─── App::handle_explore + lazy-load helpers ──────────────────────────────────

impl App {
    /// Helper: resolve the currently selected table/view/trigger name.
    /// `pub(super)` — used from `app/mod.rs`'s blob save-to-file (9), which
    /// needs the currently selected table name to rebuild the preview query.
    pub(super) fn selected_object_name(&self) -> Option<String> {
        match self.explore.selected_sidebar_item()? {
            SidebarItem::Table(idx) => self.explore.tables.get(*idx).map(|t| t.name.clone()),
            SidebarItem::View(idx) => self.explore.views.get(*idx).map(|v| v.name.clone()),
            SidebarItem::Trigger(idx) => self.explore.triggers.get(*idx).cloned(),
            _ => None,
        }
    }

    pub fn load_indexes_if_needed(&mut self) {
        if self.explore.indexes_loaded {
            return;
        }
        if let Some(name) = self.selected_object_name()
            && let Some(db) = &self.db
        {
            self.explore.indexes = db.get_index_info(&name);
            self.explore.indexes_loaded = true;
        }
    }

    pub fn load_ddl_if_needed(&mut self) {
        if self.explore.ddl_loaded {
            return;
        }
        if let Some(name) = self.selected_object_name()
            && let Some(db) = &self.db
        {
            self.explore.ddl = db.get_object_sql(&name);
            self.explore.ddl_loaded = true;
        }
    }

    pub fn compute_column_stats(&mut self) {
        if let Some(name) = self.selected_object_name()
            && let Some(db) = &self.db
        {
            let columns = self.explore.columns.clone();
            let start = std::time::Instant::now();
            self.explore.column_stats = db.get_column_stats(&name, &columns);
            let elapsed = start.elapsed();
            self.explore.column_stats_loaded = true;
            self.explore.column_stats_time =
                Some(format!("{:.1}ms", elapsed.as_secs_f64() * 1000.0));
        }
    }

    /// Run a real `SELECT COUNT(*)` for the selected table/view, replacing the
    /// estimate. Bound to `#` in the Detail panel — deferred through
    /// `pending_work` (11) so a "Counting rows…" frame paints first.
    /// Interruptible (B5): Esc/Ctrl+C while this (synchronous, potentially
    /// slow full-table scan) runs cancels it via `QueryInterruptGuard`.
    pub fn exact_row_count(&mut self) {
        let Some(name) = self.selected_object_name() else {
            return;
        };
        let Some(db) = &self.db else {
            return;
        };
        let _interrupt_guard = crate::db::QueryInterruptGuard::new(&db.conn);
        match db.row_count(&name) {
            Some(n) => {
                self.explore.row_count = Some(n);
                self.explore.row_count_exact = true;
                self.set_status(format!("Exact row count: {n}"));
            }
            None => {
                // `row_count` swallows its own error (including an
                // interrupt) into `None` — a status beats leaving "Counting
                // rows…" on screen forever with no feedback.
                self.set_status("Row count cancelled or unavailable");
            }
        }
    }

    /// Open the confirm dialog for an explicit `ANALYZE` on the selected table.
    /// Bound to `a` in the Stats sub-tab. Views have no physical storage to
    /// analyze, so this is a no-op when a view is selected.
    pub fn request_analyze(&mut self) {
        if matches!(
            self.explore.selected_sidebar_item(),
            Some(SidebarItem::View(_))
        ) {
            return;
        }
        if self.readonly {
            self.set_status("Read-only session — restart with --write to run ANALYZE");
            return;
        }
        if let Some(name) = self.selected_object_name() {
            self.confirm_dialog = Some(ConfirmDialog {
                message: "Run ANALYZE? This writes statistics into the database file.".to_string(),
                destructive_lines: vec![],
                raw_sql: String::new(),
                yes_selected: false,
                action: ConfirmAction::AnalyzeTable(name),
            });
        }
    }

    /// Execute a confirmed `ANALYZE` and refresh the displayed stats. Called
    /// from `pending_work` (11), one tick after the confirm dialog resolved.
    /// Interruptible (B5): Esc/Ctrl+C while this (synchronous, potentially
    /// slow) `ANALYZE` runs cancels it via `QueryInterruptGuard`.
    pub fn run_analyze(&mut self, table: &str) {
        if let Some(db) = &self.db {
            let _interrupt_guard = crate::db::QueryInterruptGuard::new(&db.conn);
            match db.analyze_table(table) {
                Ok(()) => {
                    let is_view = matches!(
                        self.explore.selected_sidebar_item(),
                        Some(SidebarItem::View(_))
                    );
                    self.explore.table_stats = Some(db.get_table_stats(table, is_view));
                    let msg = format!("ANALYZE completed for {table}");
                    self.query.status = msg.clone();
                    self.set_status(msg);
                }
                Err(e) => {
                    let msg = if crate::db::is_interrupt_error(&e) {
                        "ANALYZE cancelled".to_string()
                    } else {
                        format!("ANALYZE failed: {e}")
                    };
                    self.query.status = msg.clone();
                    self.set_status(msg);
                }
            }
        }
    }

    // ─── Clipboard (1b) ───────────────────────────────────────────────────────

    /// `y` in Preview (row selected): copy the row as TSV.
    fn copy_preview_row(&mut self) {
        if self.explore.right_tab != RightTab::Preview {
            return;
        }
        let Some(idx) = self.explore.preview_state.selected() else {
            self.query.status = "No row selected".to_string();
            self.set_status("No row selected");
            return;
        };
        let Some(res) = &self.explore.preview else {
            return;
        };
        let Some(row) = res.rows.get(idx) else {
            return;
        };
        let tsv = crate::export::row_to_tsv(row);
        self.copy_to_clipboard(&tsv);
    }

    /// `Y` in Preview (row selected): copy the true current cell (2a's
    /// `preview_sel_col`).
    fn copy_preview_cell(&mut self) {
        if self.explore.right_tab != RightTab::Preview {
            return;
        }
        let Some(idx) = self.explore.preview_state.selected() else {
            self.query.status = "No row selected".to_string();
            self.set_status("No row selected");
            return;
        };
        let Some(res) = &self.explore.preview else {
            return;
        };
        let Some(row) = res.rows.get(idx) else {
            return;
        };
        let Some(cell) = row.get(self.explore.preview_sel_col) else {
            return;
        };
        let text = if matches!(cell, CellValue::Null) {
            String::new()
        } else {
            cell.display().into_owned()
        };
        self.copy_to_clipboard(&text);
    }

    // ─── Cell cursor (2a) ─────────────────────────────────────────────────────

    fn preview_col_count(&self) -> usize {
        self.explore
            .preview
            .as_ref()
            .map(|r| r.columns.len())
            .unwrap_or(0)
    }

    fn preview_move_col_left(&mut self) {
        self.explore.preview_sel_col = self.explore.preview_sel_col.saturating_sub(1);
    }

    fn preview_move_col_right(&mut self) {
        let max = self.preview_col_count().saturating_sub(1);
        if self.explore.preview_sel_col < max {
            self.explore.preview_sel_col += 1;
        }
    }

    fn preview_move_col_first(&mut self) {
        self.explore.preview_sel_col = 0;
    }

    fn preview_move_col_last(&mut self) {
        self.explore.preview_sel_col = self.preview_col_count().saturating_sub(1);
    }

    // ─── Value View (2b) ──────────────────────────────────────────────────────

    /// `v` on the Preview grid: open Value View for the current cell directly,
    /// skipping Row Detail.
    fn open_value_view_from_preview(&mut self) {
        let Some(idx) = self.explore.preview_state.selected() else {
            self.query.status = "No row selected".to_string();
            return;
        };
        let Some(res) = &self.explore.preview else {
            return;
        };
        let Some(row) = res.rows.get(idx) else {
            return;
        };
        let Some(cell) = row.get(self.explore.preview_sel_col) else {
            return;
        };
        let value = cell.clone();
        let col_idx = self.explore.preview_sel_col;
        self.value_view = ValueView {
            visible: true,
            value,
            scroll: 0,
            source: super::ValueViewSource::PreviewRow {
                row_idx: idx,
                col_idx,
            },
        };
    }

    // ─── Filter + sort (2c) ───────────────────────────────────────────────────

    /// Reload the preview with the current filter/sort applied. Resets the
    /// row selection, pan, and cell cursor — the result set may look nothing
    /// like the previous one.
    pub(super) fn reload_preview_filtered(&mut self) {
        let Some(name) = self.selected_object_name() else {
            return;
        };
        let Some(db) = &self.db else {
            return;
        };
        let sort = self
            .explore
            .preview_sort
            .as_ref()
            .map(|(c, d)| (c.as_str(), *d));
        let result = db.preview_table_filtered(&name, 200, &self.explore.preview_filter, sort);
        self.explore.preview_gen = self.explore.preview_gen.wrapping_add(1);
        // (B2) Surface a load failure (e.g. a broken view) instead of
        // silently showing "Empty table".
        match result {
            Ok(res) => {
                self.explore.preview = Some(res);
                self.explore.preview_error = None;
            }
            Err(e) => {
                self.explore.preview = Some(QueryResult {
                    columns: vec![],
                    rows: vec![],
                });
                self.explore.preview_error = Some(e.to_string());
            }
        }
        self.explore.preview_state.select(None);
        self.explore.preview_x = 0;
        self.explore.preview_sel_col = 0;
        self.explore.select_first_preview_row();
    }

    /// `o` on the Preview grid: cycle asc -> desc -> none on the current
    /// column (`preview_sel_col`).
    fn cycle_preview_sort(&mut self) {
        let Some(res) = &self.explore.preview else {
            return;
        };
        let Some(col_name) = res.columns.get(self.explore.preview_sel_col).cloned() else {
            return;
        };
        let current_dir = match &self.explore.preview_sort {
            Some((c, d)) if *c == col_name => Some(*d),
            _ => None,
        };
        self.explore.preview_sort = SortDir::cycle(current_dir).map(|d| (col_name, d));
        self.reload_preview_filtered();
    }

    // ─── FK jump (2d) ─────────────────────────────────────────────────────────

    /// Move the sidebar selection to the table/view named `name`, clearing
    /// search and expanding the Tables/Views sections so the jump always
    /// succeeds if the table exists. Returns whether it was found.
    fn jump_to_table(&mut self, name: &str) -> bool {
        if !self.explore.search.is_empty() {
            self.explore.search.clear();
        }
        self.explore.tables_collapsed = false;
        self.explore.views_collapsed = false;
        self.explore.rebuild_sidebar(&self.column_cache);

        let target = self
            .explore
            .tables
            .iter()
            .position(|t| t.name == name)
            .map(SidebarItem::Table)
            .or_else(|| {
                self.explore
                    .views
                    .iter()
                    .position(|v| v.name == name)
                    .map(SidebarItem::View)
            });
        let Some(target) = target else {
            return false;
        };

        match self.explore.sidebar_items.iter().position(|i| *i == target) {
            Some(idx) => {
                self.explore.list_state.select(Some(idx));
                self.load_selected_item();
                true
            }
            None => false,
        }
    }

    /// Snapshot of the current selection + Preview filter/sort/tab (UX-B),
    /// captured just before an FK jump so `nav_back` can restore it. `None`
    /// when nothing is meaningfully selected (shouldn't normally happen —
    /// an FK jump requires a current table/view — but a jump is never
    /// blocked on this).
    fn current_nav_snapshot(&self) -> Option<NavSnapshot> {
        Some(NavSnapshot {
            object_name: self.selected_object_name()?,
            right_tab: self.explore.right_tab,
            preview_filter: self.explore.preview_filter.clone(),
            preview_sort: self.explore.preview_sort.clone(),
        })
    }

    /// `Backspace` in Explore (Sidebar or Detail, UX-B): pop the FK
    /// jump-back stack and return to the table/view the last jump was made
    /// from, restoring its Preview filter/sort/tab. `jump_to_table` ->
    /// `load_selected_item` resets `preview_filter`/`preview_sort`/
    /// `right_tab` for the newly-selected item (2c/2d — a filter/sort on the
    /// *previous* table's columns wouldn't make sense there), so the
    /// snapshot's values are restored *after* the jump, then the preview is
    /// reloaded if it's the tab being restored to.
    pub(super) fn nav_back(&mut self) {
        let Some(snap) = self.explore.nav_stack.pop() else {
            self.set_status("Nothing to go back to");
            return;
        };
        if !self.jump_to_table(&snap.object_name) {
            // The table/view vanished since the snapshot was taken (e.g. a
            // schema reload dropped it) — nothing left to restore into.
            self.set_status(format!("Table '{}' not found", snap.object_name));
            return;
        }
        self.explore.right_tab = snap.right_tab;
        self.explore.preview_filter = snap.preview_filter;
        self.explore.preview_sort = snap.preview_sort;
        if self.explore.right_tab == RightTab::Preview {
            self.reload_preview_filtered();
        }
        let msg = format!("\u{2190} back to {}", snap.object_name);
        self.query.status = msg.clone();
        self.set_status(msg);
    }

    /// `Enter` in Explore > Columns, on a row with an FK: jump to the
    /// referenced table's Columns tab. On a column with no FK, gives no-op
    /// feedback (4a) instead of doing nothing silently.
    fn follow_fk_from_columns(&mut self) {
        let Some(col_idx) = self.explore.col_state.selected() else {
            return;
        };
        let Some(col_name) = self.explore.columns.get(col_idx).map(|c| c.name.clone()) else {
            return;
        };
        let fk = self
            .explore
            .foreign_keys
            .iter()
            .find(|fk| fk.from_column == col_name)
            .cloned();
        let Some(fk) = fk else {
            self.set_status(format!("Column '{col_name}' has no foreign key"));
            return;
        };
        let to_table = fk.to_table.clone();
        // (UX-B) Snapshot before jumping — only kept if the jump succeeds.
        let snapshot = self.current_nav_snapshot();
        if self.jump_to_table(&to_table) {
            if let Some(snap) = snapshot {
                self.explore.push_nav_snapshot(snap);
            }
            self.explore.right_tab = RightTab::Columns;
            self.query.status = format!("\u{2192} {to_table}");
            self.set_status(format!("\u{2192} {to_table}"));
        } else {
            self.query.status = format!("Table '{to_table}' not found");
            self.set_status(format!("Table '{to_table}' not found"));
        }
    }

    /// `g` on the Preview grid's current cell, when its column is an FK: jump
    /// to the referenced table with the preview filter preset to
    /// `to_column = value` (exact match).
    fn follow_fk_from_preview_cell(&mut self) {
        let Some(res) = &self.explore.preview else {
            return;
        };
        let Some(col_name) = res.columns.get(self.explore.preview_sel_col).cloned() else {
            return;
        };
        let Some(row_idx) = self.explore.preview_state.selected() else {
            self.query.status = "No row selected".to_string();
            self.set_status("No row selected");
            return;
        };
        let Some(row) = res.rows.get(row_idx) else {
            return;
        };
        let Some(cell) = row.get(self.explore.preview_sel_col) else {
            return;
        };
        let value_text = cell.display().into_owned();

        let fk = self
            .explore
            .foreign_keys
            .iter()
            .find(|fk| fk.from_column == col_name)
            .cloned();
        let Some(fk) = fk else {
            let msg = format!("Column '{col_name}' is not a foreign key");
            self.query.status = msg.clone();
            self.set_status(msg);
            return;
        };

        // (UX-B) Snapshot before jumping — only kept if the jump succeeds.
        let snapshot = self.current_nav_snapshot();

        if !self.jump_to_table(&fk.to_table) {
            let msg = format!("Table '{}' not found", fk.to_table);
            self.query.status = msg.clone();
            self.set_status(msg);
            return;
        }
        if let Some(snap) = snapshot {
            self.explore.push_nav_snapshot(snap);
        }
        self.explore.right_tab = RightTab::Preview;
        self.explore.preview_filter = PreviewFilter::Eq {
            column: fk.to_column.clone(),
            value: value_text,
        };
        self.explore.preview_sort = None;
        self.reload_preview_filtered();
        let msg = format!("\u{2192} {}", fk.to_table);
        self.query.status = msg.clone();
        self.set_status(msg);
    }

    // ─── Export dialog (1c) ───────────────────────────────────────────────────

    /// `Ctrl+E` in the Detail panel: open the export dialog for the selected
    /// table/view — always exports the full table via a fresh, streaming
    /// `SELECT * FROM "table"` (never the 200-row preview).
    fn open_explore_export_dialog(&mut self) {
        let name = match self.selected_object_name() {
            Some(n) => n,
            None => {
                self.query.status = "No table selected to export".to_string();
                return;
            }
        };
        if self.db.is_none() {
            self.query.status = "No database open".to_string();
            return;
        }
        let sql = format!("SELECT * FROM {}", crate::db::quote_ident(&name));
        let ts = Local::now().format("%Y%m%d_%H%M%S").to_string();
        let filename = format!("sqex_export_{ts}.{}", ExportFormat::Csv.extension());
        let cursor = filename.chars().count();
        self.export_dialog = ExportDialog {
            visible: true,
            format: ExportFormat::Csv,
            filename,
            cursor,
            source: ExportSource::StreamQuery(sql),
            confirm_overwrite: false,
        };
    }

    pub fn handle_explore(&mut self, key: KeyEvent) -> bool {
        // Search mode captures most keys
        if self.explore.search_mode {
            match key.code {
                KeyCode::Esc => {
                    self.explore.search_mode = false;
                    self.explore.search.clear();
                    self.explore.rebuild_sidebar(&self.column_cache);
                    self.load_selected_item();
                    return true;
                }
                KeyCode::Enter => {
                    self.explore.search_mode = false;
                    self.load_selected_item();
                    return true;
                }
                // UX-C: arrows navigate the filtered list while searching —
                // only arrows, so letters still type into the search buffer.
                // Same light+debounced load as ordinary sidebar navigation
                // (UX-H) rather than the full synchronous load.
                KeyCode::Down => {
                    self.explore.select_next();
                    self.load_selected_item_light();
                    self.pending_selection_load = Some(std::time::Instant::now());
                    return true;
                }
                KeyCode::Up => {
                    self.explore.select_prev();
                    self.load_selected_item_light();
                    self.pending_selection_load = Some(std::time::Instant::now());
                    return true;
                }
                KeyCode::Backspace => {
                    self.explore.search.pop();
                    self.ensure_search_columns_loaded();
                    self.explore.rebuild_sidebar(&self.column_cache);
                    // UX-H: rebuilding the list on every keystroke is cheap,
                    // but the selection's load isn't — debounce it.
                    self.load_selected_item_light();
                    self.pending_selection_load = Some(std::time::Instant::now());
                    return true;
                }
                KeyCode::Char(c) => {
                    self.explore.search.push(c);
                    self.ensure_search_columns_loaded();
                    self.explore.rebuild_sidebar(&self.column_cache);
                    self.load_selected_item_light();
                    self.pending_selection_load = Some(std::time::Instant::now());
                    return true;
                }
                _ => return false,
            }
        }

        // Preview filter input captures all keys while editing (2c) — same
        // pattern as search_mode above.
        if self.explore.preview_filter_editing {
            match key.code {
                KeyCode::Esc => {
                    self.explore.preview_filter_editing = false;
                    self.explore.preview_filter = PreviewFilter::None;
                    self.explore.preview_filter_buf.clear();
                    self.reload_preview_filtered();
                }
                KeyCode::Enter => {
                    self.explore.preview_filter_editing = false;
                    let buf = self.explore.preview_filter_buf.trim().to_string();
                    self.explore.preview_filter = if buf.is_empty() {
                        PreviewFilter::None
                    } else {
                        PreviewFilter::Contains(buf)
                    };
                    self.reload_preview_filtered();
                }
                KeyCode::Backspace => {
                    self.explore.preview_filter_buf.pop();
                }
                KeyCode::Char(c) => {
                    self.explore.preview_filter_buf.push(c);
                }
                _ => {}
            }
            return true;
        }

        // A trigger has no columns/preview/indexes/stats — only its DDL is
        // meaningful (B6). `right_tab` is forced to `Ddl` whenever a trigger
        // becomes selected (see `load_selected_item`); this flag keeps it
        // pinned there by ignoring every key below that would otherwise move
        // away from it or kick off a doomed background query (`#`) against
        // the trigger's name.
        let detail_selection_is_trigger = matches!(
            self.explore.selected_sidebar_item(),
            Some(SidebarItem::Trigger(_))
        );

        // Ctrl+E opens the export dialog for the selected table/view (full
        // table, streaming) — only meaningful in the Detail panel, and not
        // applicable to a trigger (B6).
        if self.explore.focus == ExplorePanel::Detail
            && key.modifiers == KeyModifiers::CONTROL
            && key.code == KeyCode::Char('e')
        {
            if !detail_selection_is_trigger {
                self.open_explore_export_dialog();
            }
            return true;
        }

        match self.explore.focus {
            ExplorePanel::Sidebar => match key.code {
                // UX-H: only the cheap half runs synchronously here — the
                // expensive half (table stats, preview fetch, lazy tab
                // reload) is debounced 120ms so holding j/k on a large DB
                // doesn't stutter. See `pending_selection_load` and
                // `main.rs`'s poll loop.
                KeyCode::Down | KeyCode::Char('j') => {
                    self.explore.select_next();
                    self.load_selected_item_light();
                    self.pending_selection_load = Some(std::time::Instant::now());
                    true
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.explore.select_prev();
                    self.load_selected_item_light();
                    self.pending_selection_load = Some(std::time::Instant::now());
                    true
                }
                // UX-B: pop the FK jump-back stack.
                KeyCode::Backspace => {
                    self.nav_back();
                    true
                }
                KeyCode::Char('/') => {
                    self.explore.search_mode = true;
                    self.explore.search.clear();
                    // Prefetch (8) so the first keystroke's rebuild doesn't
                    // pay for the DB round-trip synchronously.
                    self.ensure_search_columns_loaded();
                    self.explore.rebuild_sidebar(&self.column_cache);
                    self.load_selected_item();
                    true
                }
                KeyCode::Char('r') | KeyCode::F(5) => {
                    self.reload_tables();
                    self.load_selected_item();
                    true
                }
                KeyCode::Enter => {
                    // Actionable empty state (6): with no database open there's
                    // nothing in the sidebar to load — send the user straight
                    // to Settings, where they can open a recent or type a path.
                    if self.db.is_none() {
                        self.tab = Tab::Settings;
                        self.focus = Focus::ModeContent;
                        self.set_first_subpane();
                        return true;
                    }
                    match self.explore.selected_sidebar_item().copied() {
                        Some(SidebarItem::SectionHeader(section)) => {
                            match section {
                                SidebarSection::Pragmas => {
                                    self.explore.pragmas_collapsed =
                                        !self.explore.pragmas_collapsed;
                                }
                                SidebarSection::Tables => {
                                    self.explore.tables_collapsed = !self.explore.tables_collapsed;
                                }
                                SidebarSection::Views => {
                                    self.explore.views_collapsed = !self.explore.views_collapsed;
                                }
                                SidebarSection::Triggers => {
                                    self.explore.triggers_collapsed =
                                        !self.explore.triggers_collapsed;
                                }
                            }
                            self.explore.rebuild_sidebar(&self.column_cache);
                            self.load_selected_item();
                        }
                        _ => {
                            self.load_selected_item();
                        }
                    }
                    true
                }
                KeyCode::Right | KeyCode::Char('l') => {
                    if let Some(SidebarItem::SectionHeader(section)) =
                        self.explore.selected_sidebar_item().copied()
                    {
                        let collapsed = match section {
                            SidebarSection::Pragmas => &mut self.explore.pragmas_collapsed,
                            SidebarSection::Tables => &mut self.explore.tables_collapsed,
                            SidebarSection::Views => &mut self.explore.views_collapsed,
                            SidebarSection::Triggers => &mut self.explore.triggers_collapsed,
                        };
                        if *collapsed {
                            *collapsed = false;
                            self.explore.rebuild_sidebar(&self.column_cache);
                            self.load_selected_item();
                        }
                    }
                    true
                }
                KeyCode::Left | KeyCode::Char('h') => {
                    if let Some(SidebarItem::SectionHeader(section)) =
                        self.explore.selected_sidebar_item().copied()
                    {
                        let collapsed = match section {
                            SidebarSection::Pragmas => &mut self.explore.pragmas_collapsed,
                            SidebarSection::Tables => &mut self.explore.tables_collapsed,
                            SidebarSection::Views => &mut self.explore.views_collapsed,
                            SidebarSection::Triggers => &mut self.explore.triggers_collapsed,
                        };
                        if !*collapsed {
                            *collapsed = true;
                            self.explore.rebuild_sidebar(&self.column_cache);
                            self.load_selected_item();
                        }
                    }
                    true
                }
                KeyCode::Esc => false, // bubble to TopBar
                _ => false,
            },
            ExplorePanel::Detail => match key.code {
                KeyCode::Char('c') => {
                    // No-op for a trigger (B6) — Columns doesn't apply, and
                    // `right_tab` must stay pinned to `Ddl`.
                    if !detail_selection_is_trigger {
                        self.explore.right_tab = RightTab::Columns;
                    }
                    true
                }
                KeyCode::Char('p') => {
                    if !detail_selection_is_trigger {
                        self.explore.right_tab = RightTab::Preview;
                        // UX-H: opening Preview needs its data now — cancel
                        // any pending debounced load and run the expensive
                        // half synchronously instead of waiting on it.
                        self.pending_selection_load = None;
                        self.load_selected_item_heavy();
                    }
                    true
                }
                KeyCode::Char('i') => {
                    if !detail_selection_is_trigger {
                        self.explore.right_tab = RightTab::Indexes;
                        self.load_indexes_if_needed();
                    }
                    true
                }
                KeyCode::Char('d') => {
                    self.explore.right_tab = RightTab::Ddl;
                    self.load_ddl_if_needed();
                    true
                }
                KeyCode::Char('s') => {
                    if !detail_selection_is_trigger {
                        // If already on Stats, recompute; otherwise switch and load
                        if self.explore.right_tab == RightTab::Stats {
                            self.compute_column_stats();
                        } else {
                            self.explore.right_tab = RightTab::Stats;
                            if !self.explore.column_stats_loaded {
                                // Don't auto-compute — user must press 's' again
                            }
                        }
                    }
                    true
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    match self.explore.right_tab {
                        RightTab::Columns => self.explore.scroll_col_down(),
                        RightTab::Preview => self.explore.scroll_preview_down(),
                        _ => {}
                    }
                    true
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    match self.explore.right_tab {
                        RightTab::Columns => self.explore.scroll_col_up(),
                        RightTab::Preview => self.explore.scroll_preview_up(),
                        _ => {}
                    }
                    true
                }
                // UX-A: fast navigation on the Preview grid — 20-row jumps,
                // first/last row. (`g` stays FK-jump on Preview; Columns
                // doesn't get these, keeping it consistent with Results,
                // which never binds `g` either.)
                KeyCode::Char('J') => {
                    if self.explore.right_tab == RightTab::Preview {
                        self.explore.scroll_preview_down_by(20);
                    }
                    true
                }
                KeyCode::Char('K') => {
                    if self.explore.right_tab == RightTab::Preview {
                        self.explore.scroll_preview_up_by(20);
                    }
                    true
                }
                KeyCode::Char('G') | KeyCode::End => {
                    if self.explore.right_tab == RightTab::Preview {
                        self.explore.select_last_preview_row();
                    }
                    true
                }
                KeyCode::Home => {
                    if self.explore.right_tab == RightTab::Preview {
                        self.explore.select_first_preview_row();
                    }
                    true
                }
                // UX-B: pop the FK jump-back stack (harmless/convenient here
                // too, not just in the Sidebar).
                KeyCode::Backspace => {
                    self.nav_back();
                    true
                }
                // 2a: h/l now primarily move the cell cursor within Preview
                // (panning follows the cursor — handled in the render layer,
                // which is the only place that knows how many columns fit).
                KeyCode::Left | KeyCode::Char('h') => {
                    if self.explore.right_tab == RightTab::Preview {
                        self.preview_move_col_left();
                    }
                    true
                }
                KeyCode::Right | KeyCode::Char('l') => {
                    if self.explore.right_tab == RightTab::Preview {
                        self.preview_move_col_right();
                    }
                    true
                }
                KeyCode::Char('0') => {
                    if self.explore.right_tab == RightTab::Preview {
                        self.preview_move_col_first();
                    }
                    true
                }
                KeyCode::Char('$') => {
                    if self.explore.right_tab == RightTab::Preview {
                        self.preview_move_col_last();
                    }
                    true
                }
                KeyCode::Char('f') => {
                    if self.explore.right_tab == RightTab::Preview {
                        self.explore.preview_filter_buf = match &self.explore.preview_filter {
                            PreviewFilter::Contains(s) => s.clone(),
                            _ => String::new(),
                        };
                        self.explore.preview_filter_editing = true;
                    }
                    true
                }
                KeyCode::Char('o') => {
                    if self.explore.right_tab == RightTab::Preview {
                        self.cycle_preview_sort();
                    }
                    true
                }
                KeyCode::Char('v') => {
                    if self.explore.right_tab == RightTab::Preview {
                        self.open_value_view_from_preview();
                    }
                    true
                }
                KeyCode::Char('g') => {
                    if self.explore.right_tab == RightTab::Preview {
                        self.follow_fk_from_preview_cell();
                    }
                    true
                }
                KeyCode::Enter => {
                    match self.explore.right_tab {
                        RightTab::Preview => {
                            self.explore.row_detail = self.explore.preview_state.selected();
                            self.explore.row_detail_field = 0;
                        }
                        RightTab::Columns => {
                            self.follow_fk_from_columns();
                        }
                        _ => {}
                    }
                    true
                }
                KeyCode::Char('#') => {
                    // No-op for a trigger (B6) — `COUNT(*)` against a
                    // trigger's name isn't meaningful SQL, and would leave
                    // "Counting rows…" on screen forever with no result to
                    // replace it.
                    if !detail_selection_is_trigger {
                        // Deferred (11): paint "Counting rows…" before the
                        // (synchronous) COUNT(*) runs, on the next tick.
                        self.set_status("Counting rows\u{2026}");
                        self.pending_work = Some(PendingWork::ExactCount);
                        // UX-H: this needs the current selection's data now,
                        // not after a debounced heavy load overwrites it.
                        self.pending_selection_load = None;
                    }
                    true
                }
                KeyCode::Char('a') => {
                    if self.explore.right_tab == RightTab::Stats {
                        self.request_analyze();
                    }
                    true
                }
                KeyCode::Char('y') => {
                    self.copy_preview_row();
                    true
                }
                KeyCode::Char('Y') => {
                    self.copy_preview_cell();
                    true
                }
                KeyCode::Esc => false, // bubble to TopBar
                _ => false,
            },
        }
    }
}
