pub mod explore;
pub mod query;
pub mod settings;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use edtui::EditorMode;

use crate::db::Database;
use crate::store::Store;
use crate::theme::{ThemeChoice, ThemePreference};
use crate::types::{PreviewFilter, QueryResult, TableInfo, VersionInfo};

pub use explore::{ExplorePanel, ExploreState, RightTab, SidebarItem, SidebarSection};
pub use query::{QueryPanel, QueryState, filter_history_indices};
pub use settings::SettingsState;

/// Byte offset of the `char_idx`-th character in `s` (or `s.len()` if
/// `char_idx` is past the end) — a char-safe way to compute insertion/removal
/// points from a char-index cursor. Used by the export-dialog filename input
/// (here) and the Settings path input (`settings::handle_settings_editing`).
pub(super) fn char_byte_offset(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}

/// Populate `column_cache` with every table/view's columns not already
/// present (8) — a free function (not an `App` method) so it can be called
/// from within a scope that already holds `db: &Database` borrowed from
/// `self.db`, without needing a second, conflicting `&mut self`.
fn populate_all_columns(
    db: &Database,
    tables: &[TableInfo],
    views: &[TableInfo],
    column_cache: &mut std::collections::HashMap<String, Vec<String>>,
) {
    let names: Vec<String> = tables
        .iter()
        .chain(views.iter())
        .map(|t| t.name.clone())
        .collect();
    for name in names {
        column_cache.entry(name).or_insert_with_key(|name| {
            db.get_columns(name)
                .unwrap_or_default()
                .into_iter()
                .map(|c| c.name)
                .collect()
        });
    }
}

// ─── Tabs ─────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Explore,
    Query,
    Settings,
}

// ─── Focus ────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    TopBar,
    ModeContent,
}

// ─── App ──────────────────────────────────────────────────────────────────────

// ─── Confirm Dialog ──────────────────────────────────────────────────────────

/// What to do once a `ConfirmDialog` is accepted.
#[derive(Clone)]
pub enum ConfirmAction {
    /// Run `raw_sql` through the normal query-execution path.
    Query,
    /// Run `ANALYZE` on the named table (writes `sqlite_stat1`).
    AnalyzeTable(String),
}

// ─── Deferred blocking work (11) ──────────────────────────────────────────────

/// Mirrors `query.pending_query`'s deferred-execution pattern for other
/// blocking operations: set on keypress (with a status message), drained on
/// the next tick by the main loop so one frame paints the "working" status
/// before the (synchronous) operation runs.
pub enum PendingWork {
    /// `#` in Explore Detail: run a real `COUNT(*)`.
    ExactCount,
    /// A confirmed `ANALYZE` on the named table.
    Analyze(String),
}

pub struct ConfirmDialog {
    pub message: String,
    pub destructive_lines: Vec<String>,
    pub raw_sql: String,
    pub yes_selected: bool,
    pub action: ConfirmAction,
}

// ─── Export Dialog ────────────────────────────────────────────────────────────

/// What the export dialog will run when confirmed.
pub enum ExportSource {
    /// Stream this SQL fresh (always a plain, safely re-runnable `SELECT`).
    StreamQuery(String),
    /// No safely re-runnable SQL — export exactly what's already loaded.
    InMemory,
}

pub struct ExportDialog {
    pub visible: bool,
    pub format: crate::export::ExportFormat,
    pub filename: String,
    /// Char index (not byte index) of the edit cursor within `filename`.
    pub cursor: usize,
    pub source: ExportSource,
    /// Set after the first `Enter` on a filename that already exists on disk
    /// (9) — a second `Enter` is required to actually overwrite it. Reset
    /// whenever the filename or format changes, or on Esc.
    pub confirm_overwrite: bool,
}

impl Default for ExportDialog {
    fn default() -> Self {
        Self {
            visible: false,
            format: crate::export::ExportFormat::Csv,
            filename: String::new(),
            cursor: 0,
            source: ExportSource::InMemory,
            confirm_overwrite: false,
        }
    }
}

// ─── Value View (2b) ──────────────────────────────────────────────────────────

/// Where the cell currently shown in Value View came from — set at every
/// open site (9) so `s` (save blob) knows how to re-fetch the full,
/// untruncated bytes when the in-memory `CellValue::Blob` was capped at
/// `BLOB_PREFIX_CAP`. `row_idx` is always an absolute index into the full
/// result (for `QueryRow`, `page * page_size + orig_idx` — not the
/// filtered/sorted *view* index — since it indexes into a fresh re-run of
/// `original_sql`, which has no client-side filter/sort applied).
#[derive(Clone)]
pub enum ValueViewSource {
    QueryRow { row_idx: usize, col_idx: usize },
    PreviewRow { row_idx: usize, col_idx: usize },
    None,
}

/// Full-value inspector popup: opened either from within Row Detail
/// (`Enter`/`v` there) or directly from a grid's current cell (`v`).
///
/// Esc always just hides this popup and nothing else — if it was opened from
/// within Row Detail, that popup was never closed, so it reappears
/// underneath automatically; if opened directly via `v` on a grid, there was
/// nothing else open, so Esc lands back on the grid. No extra state needed
/// to track which case applies.
pub struct ValueView {
    pub visible: bool,
    pub value: crate::types::CellValue,
    /// Line offset into the (possibly pretty-printed/hex-dumped) rendering.
    pub scroll: u16,
    /// Set at open time (9) — see `ValueViewSource`.
    pub source: ValueViewSource,
}

impl Default for ValueView {
    fn default() -> Self {
        Self {
            visible: false,
            value: crate::types::CellValue::Null,
            scroll: 0,
            source: ValueViewSource::None,
        }
    }
}

pub struct App {
    pub tab: Tab,
    pub focus: Focus,
    pub db: Option<Database>,
    pub explore: ExploreState,
    pub query: QueryState,
    pub settings: SettingsState,
    pub version_info: Option<VersionInfo>,
    pub quit: bool,
    pub quit_dialog: bool,
    pub quit_dialog_yes: bool, // true = Yes selected, false = No selected
    pub confirm_dialog: Option<ConfirmDialog>,
    pub export_dialog: ExportDialog,
    pub value_view: ValueView,
    pub store: Option<Store>,
    pub loaded_saved_query_id: Option<i64>,
    /// SQL of the loaded saved query as of load/last save — compared against
    /// the editor content for the dirty `*` indicator (4c).
    pub loaded_saved_query_sql: Option<String>,
    /// Lazy per-table column-name cache, shared by autocomplete (4a, which
    /// populates one table at a time via `columns_for_completion`) and
    /// schema-wide sidebar search (8, which needs every table/view's columns
    /// up front — see `ensure_search_columns_loaded`); cleared on
    /// `reload_tables()`.
    pub column_cache: std::collections::HashMap<String, Vec<String>>,
    /// True once `column_cache` holds every table/view's columns (8) — set by
    /// `ensure_search_columns_loaded`, reset to `false` alongside
    /// `column_cache.clear()` in `reload_tables()`. Distinct from "cache is
    /// non-empty", since autocomplete may have partially populated it first.
    pub column_cache_full: bool,
    /// The currently *resolved* palette — `theme_preference.resolve(detected_theme)`,
    /// recomputed on every `t` press. This is what's passed to
    /// `theme::set_theme()` and shown in Settings alongside the preference.
    pub theme: ThemeChoice,
    /// The user's persisted tri-state preference (`Auto`/`Dark`/`Light`).
    pub theme_preference: ThemePreference,
    /// The terminal's own light/dark background, detected once at startup in
    /// `main.rs` (before the alternate screen was set up) — never changes
    /// for the life of the process. Used to resolve `Auto`.
    pub detected_theme: ThemeChoice,
    pub help_visible: bool,
    /// Scroll offset for the Help overlay (2b), reset to 0 each time it opens.
    pub help_scroll: u16,
    /// First-run hint (5c): true until the user opens Help for the first time
    /// (persisted as the `help_seen` setting), shown in the tab bar.
    pub show_help_hint: bool,
    /// Cached counts refreshed in `reload_tables()` — avoids running SQL every
    /// frame from the Settings render path.
    pub cached_table_count: usize,
    pub cached_view_count: usize,
    /// Transient, app-wide status line (2) — shown in the footer for ~4
    /// seconds from when it was set, regardless of which tab is active.
    pub status_message: Option<(String, std::time::Instant)>,
    /// Deferred blocking work (11) — drained by the main loop on the next
    /// tick, after the current status message has had a chance to paint.
    pub pending_work: Option<PendingWork>,
    /// Set by sidebar selection-changing keystrokes (j/k/Up/Down navigation,
    /// and sidebar-search typing) instead of running the expensive half of
    /// `load_selected_item` synchronously on every keystroke (UX-H). The
    /// main loop in `main.rs` runs `load_selected_item_heavy()` and clears
    /// this once `SELECTION_LOAD_DEBOUNCE` has elapsed with no further
    /// reset — holding j/k coalesces into a single expensive reload instead
    /// of one per row scrolled past. Cleared immediately by any path that
    /// needs fresh data right away (every full `load_selected_item()` call,
    /// which is light+heavy combined, clears it first).
    pub pending_selection_load: Option<std::time::Instant>,
    /// `true` unless `--write` was passed on the CLI (read-only is the
    /// default — sqex is an inspection tool first): a process-wide session
    /// choice, applied to every `Database::open` call (the initial CLI path,
    /// Settings path edits, and opening a recent) — never just the first.
    /// SQLite itself then rejects any write with its own "attempt to write a
    /// readonly database" error; the two write paths sqex offers
    /// proactively — `ANALYZE` and a destructive query's confirm dialog —
    /// are both blocked earlier instead, with a status message in place of
    /// the confirm dialog (see `request_analyze` and `run_query`).
    pub readonly: bool,
}

/// Debounce window for the expensive half of sidebar selection loading
/// (UX-H) — see `App::pending_selection_load`.
pub const SELECTION_LOAD_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(120);

impl App {
    /// `detected_theme` is the terminal's own light/dark background as
    /// detected in `main.rs` before the alternate screen was set up — used
    /// as the default only when the user hasn't made an explicit `t`-toggle
    /// choice (persisted as the `theme` setting), which always wins.
    pub fn new(db_path: Option<String>, detected_theme: ThemeChoice, readonly: bool) -> Self {
        let path = db_path.unwrap_or_default();
        let store = Store::open().ok();

        let theme_preference = store
            .as_ref()
            .and_then(|s| s.get_setting("theme").ok().flatten())
            .and_then(|v| v.parse::<ThemePreference>().ok())
            .unwrap_or(ThemePreference::Auto);
        let theme = theme_preference.resolve(detected_theme);
        crate::theme::set_theme(theme);

        let page_size = store
            .as_ref()
            .and_then(|s| s.get_setting("page_size").ok().flatten())
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|n| settings::PAGE_SIZES.contains(n))
            .unwrap_or(200);
        let query = QueryState {
            page_size,
            ..QueryState::default()
        };

        let mut settings = SettingsState::new(&path);
        settings.recents = store
            .as_ref()
            .and_then(|s| s.list_recent(15).ok())
            .unwrap_or_default();

        let show_help_hint = store
            .as_ref()
            .and_then(|s| s.get_setting("help_seen").ok().flatten())
            .is_none();

        let mut app = Self {
            tab: Tab::Explore,
            focus: Focus::TopBar,
            db: None,
            explore: ExploreState::default(),
            query,
            settings,
            version_info: None,
            quit: false,
            quit_dialog: false,
            quit_dialog_yes: true,
            confirm_dialog: None,
            export_dialog: ExportDialog::default(),
            value_view: ValueView::default(),
            store,
            loaded_saved_query_id: None,
            loaded_saved_query_sql: None,
            column_cache: std::collections::HashMap::new(),
            column_cache_full: false,
            theme,
            theme_preference,
            detected_theme,
            help_visible: false,
            help_scroll: 0,
            show_help_hint,
            cached_table_count: 0,
            cached_view_count: 0,
            status_message: None,
            pending_work: None,
            pending_selection_load: None,
            readonly,
        };
        if !path.is_empty() {
            app.open_db(&path);
        }
        app
    }

    pub fn open_db(&mut self, path: &str) {
        match Database::open(path, self.readonly) {
            Ok(db) => {
                self.settings.error = None;
                self.settings.input = path.to_string();
                self.settings.cursor = self.settings.input.chars().count();
                self.version_info = Some(db.version_info());
                self.db = Some(db);
                if let Some(store) = &self.store {
                    let _ = store.upsert_recent(path);
                    // Restore this database's persisted query history (4b).
                    self.query.history = store.list_history(path, 200).unwrap_or_default();
                    self.query.history_state.select(None);
                    // A filter scoped to the previous DB's history wouldn't
                    // make sense against a freshly loaded one.
                    self.query.history_filter.clear();
                    self.query.history_filter_editing = false;
                    self.query.history_filter_buf.clear();
                }
                self.refresh_recents();
                self.reload_tables();
                self.load_selected_item();
            }
            Err(e) => {
                self.settings.error = Some(format!("Failed to open: {e}"));
            }
        }
    }

    /// Reload the cached recents list from the Store (called after any change
    /// — never from the render path, so Settings never writes/reads Store
    /// per-frame).
    fn refresh_recents(&mut self) {
        if let Some(store) = &self.store {
            self.settings.recents = store.list_recent(15).unwrap_or_default();
        }
        let len = self.settings.recents.len();
        if self.settings.recents_selected >= len {
            self.settings.recents_selected = len.saturating_sub(1);
        }
    }

    pub fn reload_tables(&mut self) {
        if let Some(db) = &self.db {
            match db.get_tables() {
                Ok(all) => {
                    self.explore.tables = all
                        .iter()
                        .filter(|t| t.table_type == "table")
                        .cloned()
                        .collect();
                    self.explore.views = all
                        .iter()
                        .filter(|t| t.table_type == "view")
                        .cloned()
                        .collect();
                }
                Err(e) => {
                    self.explore.tables = vec![];
                    self.explore.views = vec![];
                    self.query.status = format!("Error loading tables: {e}");
                }
            }
            self.explore.pragmas = db.get_pragmas();
            self.explore.triggers = db.get_triggers();

            // Column caches are keyed off the current schema (4a/8) — clear
            // both before anything reads them. If a search is currently
            // active, eagerly repopulate for every table/view right away
            // (rather than lazily on the next keystroke) so the column-match
            // filter stays accurate against the just-reloaded schema instead
            // of matching against stale/deleted tables for one frame.
            self.column_cache.clear();
            self.column_cache_full = false;
            if !self.explore.search.is_empty() {
                populate_all_columns(
                    db,
                    &self.explore.tables,
                    &self.explore.views,
                    &mut self.column_cache,
                );
                self.column_cache_full = true;
            }

            self.explore.rebuild_sidebar(&self.column_cache);
            self.cached_table_count = self.explore.tables.len();
            self.cached_view_count = self.explore.views.len();

            // Rebuild the autocomplete candidate list (4a): table/view names
            // + SQL keywords. Column names are cached lazily per table.
            let mut names: Vec<crate::types::CompletionItem> = Vec::new();
            for t in &self.explore.tables {
                names.push(crate::types::CompletionItem {
                    label: t.name.clone(),
                    kind: crate::types::CompletionKind::Table,
                });
            }
            for v in &self.explore.views {
                names.push(crate::types::CompletionItem {
                    label: v.name.clone(),
                    kind: crate::types::CompletionKind::View,
                });
            }
            for kw in crate::sql::SQL_KEYWORDS {
                names.push(crate::types::CompletionItem {
                    label: (*kw).to_string(),
                    kind: crate::types::CompletionKind::Keyword,
                });
            }
            self.query.schema_names = names;
        }
        self.load_selected_item();
    }

    /// Populate `column_cache` for every table/view (8), not just the ones
    /// autocomplete has touched — called on first search use per reload
    /// generation (`column_cache_full` guards repeat calls) rather than
    /// eagerly in `reload_tables`, since most sessions never search by
    /// column name. Called from `handle_explore`'s search-mode key handling,
    /// which is never inside a `self.db` borrow, so a `&mut self` method is
    /// safe here (contrast `reload_tables`, which inlines the equivalent
    /// `populate_all_columns` call because it *is* inside one).
    pub(crate) fn ensure_search_columns_loaded(&mut self) {
        if self.column_cache_full {
            return;
        }
        if let Some(db) = &self.db {
            populate_all_columns(
                db,
                &self.explore.tables,
                &self.explore.views,
                &mut self.column_cache,
            );
        }
        self.column_cache_full = true;
    }

    /// Light + heavy combined (UX-H) — the full, synchronous reload every
    /// programmatic caller (FK jump, `reload_tables`, Enter, `r`/F5, ...)
    /// keeps using. Clears `pending_selection_load` first: whatever is about
    /// to run here makes any still-pending debounced heavy load redundant.
    pub fn load_selected_item(&mut self) {
        self.pending_selection_load = None;
        self.load_selected_item_light();
        self.load_selected_item_heavy();
    }

    /// Shared body of `load_selected_item_light`'s Table/View arms (Fix 4) —
    /// identical except for `foreign_keys`: a table's are fetched via
    /// `get_foreign_keys`, while a view (which can't have foreign keys of
    /// its own) always has the list cleared, even with no DB open — unlike
    /// the table case, which only touches `foreign_keys` when a DB is open,
    /// leaving a stale value in place otherwise (preserved from the
    /// pre-merge behavior).
    fn load_table_or_view_light(&mut self, name: &str, is_view: bool) {
        self.explore.col_state.select(None);
        self.explore.preview_state.select(None);
        self.explore.preview_x = 0;
        self.explore.preview_sel_col = 0;
        self.explore.row_detail = None;
        self.explore.row_detail_field = 0;
        // Filter/sort are scoped to the selected table (2c) — a
        // filter on the previous table's columns wouldn't make sense.
        self.explore.preview_filter = crate::types::PreviewFilter::None;
        self.explore.preview_filter_editing = false;
        self.explore.preview_filter_buf.clear();
        self.explore.preview_sort = None;
        // Reset lazy-loaded detail data
        self.explore.indexes.clear();
        self.explore.indexes_loaded = false;
        self.explore.ddl = None;
        self.explore.ddl_loaded = false;
        self.explore.column_stats.clear();
        self.explore.column_stats_loaded = false;
        self.explore.column_stats_time = None;
        if is_view {
            self.explore.foreign_keys.clear();
        }
        // A new selection always clears a stale preview error (B2) — set
        // again by the heavy load only if the fresh load itself fails.
        self.explore.preview_error = None;
        // Stale data from the previous selection must not linger through
        // the debounce window (UX-H) — the heavy load hasn't run yet, so
        // these become the "Loading…" states.
        self.explore.preview = None;
        self.explore.table_stats = None;
        self.explore.preview_gen = self.explore.preview_gen.wrapping_add(1);
        if let Some(db) = &self.db {
            self.explore.columns = db.get_columns(name).unwrap_or_default();
            if !is_view {
                self.explore.foreign_keys = db.get_foreign_keys(name);
            }
            let (est, exact) = db.row_count_estimate(name);
            self.explore.row_count = est;
            self.explore.row_count_exact = exact;
        }
    }

    /// Cheap half of `load_selected_item` (UX-H): resets per-selection
    /// state and loads columns/foreign-keys/the row-count estimate — safe to
    /// run on every sidebar navigation keystroke without stutter. Also
    /// clears `preview`/`table_stats` to `None` so the existing "Loading
    /// preview…"/"Loading stats…" render placeholders cover the frames
    /// before `load_selected_item_heavy` (deferred by
    /// `pending_selection_load`'s debounce, or run back-to-back by the
    /// combined `load_selected_item` above) fills them back in.
    pub fn load_selected_item_light(&mut self) {
        let selected = match self.explore.selected_sidebar_item() {
            Some(item) => *item,
            None => return,
        };
        match selected {
            SidebarItem::Table(idx) => {
                let name = match self.explore.tables.get(idx) {
                    Some(t) => t.name.clone(),
                    None => return,
                };
                self.load_table_or_view_light(&name, false);
            }
            SidebarItem::View(idx) => {
                let name = match self.explore.views.get(idx) {
                    Some(v) => v.name.clone(),
                    None => return,
                };
                self.load_table_or_view_light(&name, true);
            }
            SidebarItem::Trigger(idx) => {
                // A trigger has no heavy component (no stats, no preview) —
                // everything about it is cheap, so it's all done here.
                let name = match self.explore.triggers.get(idx) {
                    Some(n) => n.clone(),
                    None => return,
                };
                self.explore.columns.clear();
                self.explore.foreign_keys.clear();
                self.explore.preview = None;
                self.explore.preview_error = None;
                self.explore.preview_gen = self.explore.preview_gen.wrapping_add(1);
                self.explore.row_count = None;
                self.explore.row_count_exact = false;
                self.explore.table_stats = None;
                self.explore.indexes.clear();
                self.explore.indexes_loaded = false;
                self.explore.column_stats.clear();
                self.explore.column_stats_loaded = false;
                self.explore.column_stats_time = None;
                // Load DDL immediately for triggers
                self.explore.ddl_loaded = false;
                if let Some(db) = &self.db {
                    self.explore.ddl = db.get_object_sql(&name);
                    self.explore.ddl_loaded = true;
                }
                self.explore.right_tab = RightTab::Ddl;
            }
            SidebarItem::Pragma(_) => {
                // No heavy component either — see the Trigger arm above.
                self.explore.columns.clear();
                self.explore.foreign_keys.clear();
                self.explore.preview = None;
                self.explore.preview_error = None;
                self.explore.preview_gen = self.explore.preview_gen.wrapping_add(1);
                self.explore.row_count = None;
                self.explore.row_count_exact = false;
                self.explore.table_stats = None;
                self.explore.indexes.clear();
                self.explore.indexes_loaded = false;
                self.explore.ddl = None;
                self.explore.ddl_loaded = false;
                self.explore.column_stats.clear();
                self.explore.column_stats_loaded = false;
                self.explore.column_stats_time = None;
            }
            SidebarItem::SectionHeader(_) => {}
        }
    }

    /// Expensive half of `load_selected_item` (UX-H): `get_table_stats`, the
    /// preview fetch, and the lazy right-tab reload (Indexes/DDL) — the part
    /// that stutters if run on every j/k keystroke on a large database. A
    /// no-op for Trigger/Pragma/section-header selections, which have no
    /// heavy component (handled entirely by `load_selected_item_light`).
    /// Reads `right_tab` fresh (rather than a value captured at debounce
    /// start) so it reflects wherever the user's landed by the time this
    /// actually runs.
    pub fn load_selected_item_heavy(&mut self) {
        let selected = match self.explore.selected_sidebar_item() {
            Some(item) => *item,
            None => return,
        };
        match selected {
            SidebarItem::Table(idx) => {
                let name = match self.explore.tables.get(idx) {
                    Some(t) => t.name.clone(),
                    None => return,
                };
                self.load_table_or_view_heavy(&name, false);
            }
            SidebarItem::View(idx) => {
                let name = match self.explore.views.get(idx) {
                    Some(v) => v.name.clone(),
                    None => return,
                };
                self.load_table_or_view_heavy(&name, true);
            }
            SidebarItem::Trigger(_) | SidebarItem::Pragma(_) | SidebarItem::SectionHeader(_) => {}
        }
    }

    /// Shared body of `load_selected_item_heavy`'s Table/View arms (Fix 4) —
    /// identical except that `get_table_stats` is told which kind it's
    /// looking at (a view has no physical storage of its own).
    fn load_table_or_view_heavy(&mut self, name: &str, is_view: bool) {
        if let Some(db) = &self.db {
            self.explore.table_stats = Some(db.get_table_stats(name, is_view));
            if self.explore.right_tab == RightTab::Preview {
                // (B2) A load failure (e.g. a broken view) is shown, not
                // silently swallowed into "Empty table".
                match db.preview_table(name, 200) {
                    Ok(res) => self.explore.preview = Some(res),
                    Err(e) => {
                        self.explore.preview = Some(QueryResult {
                            columns: vec![],
                            rows: vec![],
                        });
                        self.explore.preview_error = Some(e.to_string());
                    }
                }
                self.explore.preview_gen = self.explore.preview_gen.wrapping_add(1);
                self.explore.select_first_preview_row();
            } else {
                self.explore.preview = None;
                self.explore.preview_gen = self.explore.preview_gen.wrapping_add(1);
            }
        }
        // Reload the currently active lazy tab (B7) — otherwise Indexes/DDL
        // show "Loading…" forever until the user re-presses i/d.
        match self.explore.right_tab {
            RightTab::Indexes => self.load_indexes_if_needed(),
            RightTab::Ddl => self.load_ddl_if_needed(),
            _ => {}
        }
    }

    // ─── Event handling ───────────────────────────────────────────────────────

    pub fn handle_event(&mut self, event: Event) {
        if let Event::Key(key) = event {
            // Windows (and some terminals under crossterm) report both Press
            // and Release for every physical keypress (B7) — without this
            // guard a single `j` press would advance the selection twice.
            // Repeat is left alone: holding a key down must keep repeating.
            if key.kind == crossterm::event::KeyEventKind::Release {
                return;
            }

            // Global: Ctrl+C opens the quit dialog, superseding every other
            // dialog/popup — checked before all of them (including the quit
            // dialog's own key handling below, confirm/export dialogs, Value
            // View, Row Detail, and Help). If the quit dialog is *already*
            // open, a second Ctrl+C quits immediately (users mash it).
            // Unlike Ctrl+D, this is NOT guarded on the Query editor's mode:
            // edtui 0.11.2 has no Ctrl+C binding of its own (verified against
            // its key-event source — every `KeyEvent::Ctrl('c')` in the vim
            // keymap doesn't exist; only plain `c` for "change"), so there is
            // nothing to shadow and terminal instinct wins unconditionally.
            // Cancelling an open confirm/export dialog into a quit prompt is
            // acceptable — their state isn't cleared, just no longer reached
            // (quit_dialog is checked first), so declining the quit prompt
            // (No/Esc) resumes whatever was open before.
            if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('c') {
                if self.quit_dialog {
                    self.quit = true;
                } else {
                    self.quit_dialog = true;
                    self.quit_dialog_yes = true;
                }
                return;
            }

            // Quit dialog intercepts all keys when visible
            if self.quit_dialog {
                match key.code {
                    KeyCode::Left
                    | KeyCode::Char('h')
                    | KeyCode::Char('y')
                    | KeyCode::Char('Y') => {
                        self.quit_dialog_yes = true;
                        if matches!(key.code, KeyCode::Char('y') | KeyCode::Char('Y')) {
                            self.quit = true;
                        }
                    }
                    KeyCode::Right
                    | KeyCode::Char('l')
                    | KeyCode::Char('n')
                    | KeyCode::Char('N') => {
                        self.quit_dialog_yes = false;
                        if matches!(key.code, KeyCode::Char('n') | KeyCode::Char('N')) {
                            self.quit_dialog = false;
                        }
                    }
                    KeyCode::Enter => {
                        if self.quit_dialog_yes {
                            self.quit = true;
                        } else {
                            self.quit_dialog = false;
                        }
                    }
                    KeyCode::Esc => {
                        self.quit_dialog = false;
                    }
                    _ => {}
                }
                return;
            }

            // Confirm dialog intercepts all keys when visible
            if let Some(ref mut dialog) = self.confirm_dialog {
                match key.code {
                    KeyCode::Left
                    | KeyCode::Char('h')
                    | KeyCode::Char('y')
                    | KeyCode::Char('Y') => {
                        dialog.yes_selected = true;
                        if matches!(key.code, KeyCode::Char('y') | KeyCode::Char('Y')) {
                            self.resolve_confirm();
                        }
                    }
                    KeyCode::Right
                    | KeyCode::Char('l')
                    | KeyCode::Char('n')
                    | KeyCode::Char('N') => {
                        dialog.yes_selected = false;
                        if matches!(key.code, KeyCode::Char('n') | KeyCode::Char('N')) {
                            self.confirm_dialog = None;
                            self.query.status = "Cancelled".to_string();
                        }
                    }
                    KeyCode::Enter => {
                        if dialog.yes_selected {
                            self.resolve_confirm();
                        } else {
                            self.confirm_dialog = None;
                            self.query.status = "Cancelled".to_string();
                        }
                    }
                    KeyCode::Esc => {
                        self.confirm_dialog = None;
                        self.query.status = "Cancelled".to_string();
                    }
                    _ => {}
                }
                return;
            }

            // Export dialog intercepts all keys when visible
            if self.export_dialog.visible {
                self.handle_export_dialog_key(key);
                return;
            }

            // Value View intercepts all keys when visible — it can sit on top
            // of the Row Detail popup (opened from within it), so it must be
            // checked before the row-detail-popup block below.
            if self.value_view.visible {
                self.handle_value_view_key(key);
                return;
            }

            // Global: Ctrl+D opens quit dialog (but not when the query editor is active —
            // edtui uses Ctrl+D for half-page-down in Normal mode)
            if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('d') {
                // "Editor active" requires content focus — when the TopBar has
                // focus, keys never reach edtui, so Ctrl+D must quit even if
                // the Query tab's remembered subpane is the editor.
                let editor_active = self.focus == Focus::ModeContent
                    && self.tab == Tab::Query
                    && self.query.focus == QueryPanel::Editor
                    && self.query.editor.mode != EditorMode::Insert;
                if !editor_active {
                    self.quit_dialog = true;
                    self.quit_dialog_yes = true;
                    return;
                }
            }

            // Row-detail popup intercepts all keys
            let detail_open = match self.tab {
                Tab::Explore => self.explore.row_detail.is_some(),
                Tab::Query => self.query.row_detail.is_some(),
                Tab::Settings => false,
            };
            if detail_open {
                match key.code {
                    KeyCode::Down | KeyCode::Char('j') => self.row_detail_select_next(),
                    KeyCode::Up | KeyCode::Char('k') => self.row_detail_select_prev(),
                    KeyCode::Enter | KeyCode::Char('v') => self.open_value_view_from_row_detail(),
                    KeyCode::Char('y') => self.copy_row_detail_field(),
                    KeyCode::Esc | KeyCode::Char('q') => match self.tab {
                        Tab::Explore => self.explore.row_detail = None,
                        Tab::Query => self.query.row_detail = None,
                        _ => {}
                    },
                    _ => {}
                }
                return;
            }

            // Help overlay intercepts Esc to close, j/k/arrows to scroll
            if self.help_visible {
                match key.code {
                    KeyCode::Esc => {
                        self.help_visible = false;
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        self.help_scroll = self.help_scroll.saturating_add(1);
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        self.help_scroll = self.help_scroll.saturating_sub(1);
                    }
                    _ => {}
                }
                return;
            }

            // ? / F1: open help (guard against Query editor Insert mode)
            let in_editor_insert = self.tab == Tab::Query
                && self.query.focus == QueryPanel::Editor
                && self.query.editor.mode == EditorMode::Insert;
            let editing_settings_path = self.tab == Tab::Settings && self.settings.editing;
            // Same for sidebar search and the grid filter inputs — `?` must
            // insert into the buffer, not pop Help.
            let in_text_input = editing_settings_path
                || (self.tab == Tab::Explore
                    && (self.explore.search_mode || self.explore.preview_filter_editing))
                || (self.tab == Tab::Query
                    && (self.query.results_filter_editing || self.query.history_filter_editing));
            if !in_editor_insert && !in_text_input {
                match key.code {
                    KeyCode::Char('?') | KeyCode::F(1) => {
                        self.open_help();
                        return;
                    }
                    _ => {}
                }
            }

            // Global tab-switch hotkeys (1): uppercase `E`/`Q`/`I` switch tabs
            // from any focus, not just TopBar (which already handles them via
            // `handle_topbar`, both cases). Lowercase `e`/`q`/`i` keep their
            // context meanings (Settings edit-path, saved-pane edit-title,
            // ...) — only uppercase is global. Never while the Query editor
            // is focused (edtui owns all keys there — `E` is a vim motion),
            // any text input is active, or the Saved Queries pane is open
            // (it owns all keys while visible, like the dialogs above).
            if self.focus == Focus::ModeContent && !in_text_input && !self.query.saved_pane_visible
            {
                let editor_focused =
                    self.tab == Tab::Query && self.query.focus == QueryPanel::Editor;
                if !editor_focused {
                    match key.code {
                        KeyCode::Char('E') => {
                            self.tab = Tab::Explore;
                            self.focus = Focus::ModeContent;
                            self.set_first_subpane();
                            return;
                        }
                        KeyCode::Char('Q') => {
                            self.tab = Tab::Query;
                            self.focus = Focus::ModeContent;
                            self.set_first_subpane();
                            return;
                        }
                        KeyCode::Char('I') => {
                            self.tab = Tab::Settings;
                            self.focus = Focus::ModeContent;
                            self.set_first_subpane();
                            return;
                        }
                        _ => {}
                    }
                }
            }

            // Tab: advance through pane ring
            if key.code == KeyCode::Tab && !key.modifiers.contains(KeyModifiers::SHIFT) {
                // The autocomplete popup owns Tab while active (4a): cycle the
                // selection instead of moving focus.
                if self.tab == Tab::Query && self.query.completion_active {
                    self.handle_query(key);
                    return;
                }
                // While editing the Settings path field, Tab means "complete
                // path" — never hand focus away mid-edit.
                if self.tab == Tab::Settings && self.settings.editing {
                    self.complete_settings_path();
                    return;
                }
                // Commit sidebar search off (keep the filter) before moving focus —
                // otherwise Tab leaves search_mode active while focus moves away (B17).
                if self.tab == Tab::Explore && self.explore.search_mode {
                    self.explore.search_mode = false;
                    self.load_selected_item();
                }
                self.commit_filter_editing();
                match self.focus {
                    Focus::TopBar => {
                        self.focus = Focus::ModeContent;
                        self.set_first_subpane();
                    }
                    Focus::ModeContent => {
                        if !self.advance_subpane() {
                            self.focus = Focus::TopBar;
                        }
                    }
                }
                return;
            }

            // Shift+Tab: retreat through pane ring
            if key.code == KeyCode::BackTab {
                // Autocomplete popup owns Shift+Tab while active (4a).
                if self.tab == Tab::Query && self.query.completion_active {
                    self.handle_query(key);
                    return;
                }
                // Ignore while editing the Settings path — must Esc/Enter out
                // of edit mode before focus can move.
                if self.tab == Tab::Settings && self.settings.editing {
                    return;
                }
                if self.tab == Tab::Explore && self.explore.search_mode {
                    self.explore.search_mode = false;
                    self.load_selected_item();
                }
                self.commit_filter_editing();
                match self.focus {
                    Focus::TopBar => {
                        self.focus = Focus::ModeContent;
                        self.set_last_subpane();
                    }
                    Focus::ModeContent => {
                        if !self.retreat_subpane() {
                            self.focus = Focus::TopBar;
                        }
                    }
                }
                return;
            }

            // Esc: component gets first shot, then TopBar
            if key.code == KeyCode::Esc {
                match self.focus {
                    Focus::ModeContent => {
                        if !self.delegate_key(key) {
                            self.focus = Focus::TopBar;
                        }
                    }
                    Focus::TopBar => {
                        // Already at TopBar — Esc is a no-op (consistent with
                        // "Esc always moves toward TopBar" documented model)
                    }
                }
                return;
            }

            // Normal key routing
            match self.focus {
                Focus::TopBar => self.handle_topbar(key),
                Focus::ModeContent => {
                    self.delegate_key(key);
                }
            }
        }
    }

    /// Take the confirmed dialog and dispatch its action, whatever tab it
    /// originated from. `AnalyzeTable` is routed through `pending_work` (11)
    /// rather than run directly, so a "Running ANALYZE…" frame paints before
    /// the (synchronous, potentially slow) `ANALYZE` actually runs.
    fn resolve_confirm(&mut self) {
        if let Some(dialog) = self.confirm_dialog.take() {
            match dialog.action {
                ConfirmAction::Query => self.execute_confirmed(&dialog.raw_sql),
                ConfirmAction::AnalyzeTable(table) => {
                    self.set_status(format!("Running ANALYZE on {table}\u{2026}"));
                    self.pending_work = Some(PendingWork::Analyze(table));
                }
            }
        }
    }

    // ─── Global status line (2) ──────────────────────────────────────────────

    /// Set the app-wide transient status line, shown in the footer for ~4
    /// seconds regardless of the active tab — the cross-tab counterpart to
    /// `query.status` (which only ever surfaces in the Query > Results
    /// title). Existing `query.status` writes are left in place; call sites
    /// that feed both call this in addition.
    pub fn set_status(&mut self, msg: impl Into<String>) {
        self.status_message = Some((msg.into(), std::time::Instant::now()));
    }

    // ─── Clipboard ──────────────────────────────────────────────────────────────

    /// Copy `text` to the system clipboard, setting `query.status` (the app's
    /// one ephemeral status line, already shared across tabs) on success or
    /// failure. Returns whether the copy succeeded, so callers can layer a
    /// more specific message (row/cell/row-count) on top of the default one
    /// without clobbering a failure message.
    ///
    /// Creates the clipboard handle per call rather than holding one on `App`
    /// — on headless/sandboxed environments `arboard::Clipboard::new()` can
    /// fail, and that must degrade to a status message, never a panic.
    pub fn copy_to_clipboard(&mut self, text: &str) -> bool {
        match arboard::Clipboard::new().and_then(|mut cb| cb.set_text(text.to_string())) {
            Ok(()) => {
                self.query.status = "Copied to clipboard".to_string();
                self.set_status("Copied to clipboard");
                true
            }
            Err(e) => {
                let msg = format!("Clipboard unavailable: {e}");
                self.query.status = msg.clone();
                self.set_status(msg);
                false
            }
        }
    }

    // ─── Row Detail field selection + Value View (2b) ────────────────────────

    /// The `CellValue` currently selected within the open Row Detail popup
    /// (row from `row_detail`, column from `row_detail_field`), whichever tab
    /// it belongs to.
    fn row_detail_current_cell(&self) -> Option<&crate::types::CellValue> {
        match self.tab {
            Tab::Explore => {
                let idx = self.explore.row_detail?;
                let res = self.explore.preview.as_ref()?;
                let row = res.rows.get(idx)?;
                row.get(self.explore.row_detail_field)
            }
            Tab::Query => {
                let idx = self.query.row_detail?;
                let res = match &self.query.results {
                    Some(Ok(r)) => r,
                    _ => return None,
                };
                let row = res.rows.get(idx)?;
                row.get(self.query.row_detail_field)
            }
            Tab::Settings => None,
        }
    }

    fn row_detail_field_count(&self) -> usize {
        match self.tab {
            Tab::Explore => self
                .explore
                .preview
                .as_ref()
                .map(|r| r.columns.len())
                .unwrap_or(0),
            Tab::Query => match &self.query.results {
                Some(Ok(r)) => r.columns.len(),
                _ => 0,
            },
            Tab::Settings => 0,
        }
    }

    /// `j`/Down in Row Detail: select the next field.
    fn row_detail_select_next(&mut self) {
        let count = self.row_detail_field_count();
        if count == 0 {
            return;
        }
        let max = count - 1;
        match self.tab {
            Tab::Explore => {
                self.explore.row_detail_field = (self.explore.row_detail_field + 1).min(max);
            }
            Tab::Query => {
                self.query.row_detail_field = (self.query.row_detail_field + 1).min(max);
            }
            Tab::Settings => {}
        }
    }

    /// `k`/Up in Row Detail: select the previous field.
    fn row_detail_select_prev(&mut self) {
        match self.tab {
            Tab::Explore => {
                self.explore.row_detail_field = self.explore.row_detail_field.saturating_sub(1);
            }
            Tab::Query => {
                self.query.row_detail_field = self.query.row_detail_field.saturating_sub(1);
            }
            Tab::Settings => {}
        }
    }

    /// `y` in Row Detail: copy the selected field's raw value (upgrade from
    /// the Phase 1b whole-row copy).
    fn copy_row_detail_field(&mut self) {
        match self.row_detail_current_cell() {
            Some(v) => {
                let text = if matches!(v, crate::types::CellValue::Null) {
                    String::new()
                } else {
                    v.display().into_owned()
                };
                self.copy_to_clipboard(&text);
            }
            None => {
                self.query.status = "Nothing to copy".to_string();
                self.set_status("Nothing to copy");
            }
        }
    }

    /// `Enter`/`v` in Row Detail: open Value View for the selected field,
    /// leaving Row Detail open underneath (Esc returns to it).
    fn open_value_view_from_row_detail(&mut self) {
        match self.row_detail_current_cell() {
            Some(v) => {
                let value = v.clone();
                let source = match self.tab {
                    Tab::Explore => {
                        let row_idx = self.explore.row_detail.unwrap_or(0);
                        ValueViewSource::PreviewRow {
                            row_idx,
                            col_idx: self.explore.row_detail_field,
                        }
                    }
                    Tab::Query => {
                        let orig_idx = self.query.row_detail.unwrap_or(0);
                        let row_idx = self.query.current_page * self.query.page_size + orig_idx;
                        ValueViewSource::QueryRow {
                            row_idx,
                            col_idx: self.query.row_detail_field,
                        }
                    }
                    Tab::Settings => ValueViewSource::None,
                };
                self.value_view = ValueView {
                    visible: true,
                    value,
                    scroll: 0,
                    source,
                };
            }
            None => {
                self.query.status = "Nothing to view".to_string();
            }
        }
    }

    fn handle_value_view_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.value_view.visible = false;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.value_view.scroll = self.value_view.scroll.saturating_add(1);
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.value_view.scroll = self.value_view.scroll.saturating_sub(1);
            }
            KeyCode::Char('y') => {
                let text = if matches!(self.value_view.value, crate::types::CellValue::Null) {
                    String::new()
                } else {
                    self.value_view.value.display().into_owned()
                };
                self.copy_to_clipboard(&text);
            }
            KeyCode::Char('s') => {
                if matches!(self.value_view.value, crate::types::CellValue::Blob { .. }) {
                    self.save_blob_to_file();
                }
            }
            _ => {}
        }
    }

    /// `s` in Value View, blob values only (9): re-fetch the full,
    /// untruncated bytes (the in-memory `CellValue::Blob` holds at most
    /// `BLOB_PREFIX_CAP`) and write them to `sqex_blob_{ts}.bin` in the
    /// current working directory. Never writes a truncated blob — any
    /// re-fetch failure, a length mismatch against the cell's known true
    /// length, or a *content* mismatch against the cached prefix (below)
    /// aborts with a status message and no file written.
    fn save_blob_to_file(&mut self) {
        let crate::types::CellValue::Blob {
            len: expected_len,
            prefix: expected_prefix,
        } = &self.value_view.value
        else {
            return;
        };
        let expected_len = *expected_len;
        // Re-fetching steps to row N of a fresh re-run of the same SQL (9) —
        // without an ORDER BY, SQLite doesn't guarantee row order, so a
        // length match alone doesn't prove it's the *same* blob if the
        // underlying data changed between the original load and this save.
        // Cloned so it outlives the borrow of `self.value_view.value` below.
        let expected_prefix = expected_prefix.clone();

        let bytes = match self.value_view.source.clone() {
            ValueViewSource::QueryRow { row_idx, col_idx } => {
                if !self.query.paginatable || self.query.original_sql.is_empty() {
                    self.set_status("Cannot re-fetch full blob for this result");
                    return;
                }
                let Some(db) = &self.db else {
                    self.set_status("No database open");
                    return;
                };
                db.fetch_blob_from_query(&self.query.original_sql, row_idx, col_idx)
            }
            ValueViewSource::PreviewRow { row_idx, col_idx } => {
                let Some(name) = self.selected_object_name() else {
                    self.set_status("Cannot re-fetch full blob for this result");
                    return;
                };
                let Some(db) = &self.db else {
                    self.set_status("No database open");
                    return;
                };
                let sort = self
                    .explore
                    .preview_sort
                    .as_ref()
                    .map(|(c, d)| (c.as_str(), *d));
                db.fetch_preview_blob(&name, &self.explore.preview_filter, sort, row_idx, col_idx)
            }
            ValueViewSource::None => {
                self.set_status("Cannot re-fetch full blob for this result");
                return;
            }
        };

        match bytes {
            Ok(data) => {
                if data.len() != expected_len {
                    self.set_status(format!(
                        "Blob length mismatch (expected {expected_len}, got {}) \u{2014} not written",
                        data.len()
                    ));
                    return;
                }
                // (9) Same length is not proof it's the same blob — compare
                // the cached prefix bytes too. A mismatch means the row
                // changed (or a different row landed at the same index)
                // between the original load and this re-fetch.
                if data.get(..expected_prefix.len()) != Some(expected_prefix.as_slice()) {
                    self.set_status("Blob content changed \u{2014} not written".to_string());
                    return;
                }
                let ts = chrono::Local::now().format("%Y%m%d_%H%M%S").to_string();
                let filename = format!("sqex_blob_{ts}.bin");
                match std::fs::write(&filename, &data) {
                    Ok(()) => {
                        let abs_path = std::fs::canonicalize(&filename)
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|_| filename.clone());
                        self.set_status(format!("Wrote {} bytes to {abs_path}", data.len()));
                    }
                    Err(e) => {
                        self.set_status(format!("Failed to write blob: {e}"));
                    }
                }
            }
            Err(e) => {
                self.set_status(format!("Failed to re-fetch blob: {e}"));
            }
        }
    }

    // ─── Export dialog ────────────────────────────────────────────────────────

    /// Open the Help overlay. The first open ever also retires the tab bar's
    /// "press ? for help" first-run hint, persistently (5c).
    fn open_help(&mut self) {
        self.help_visible = true;
        self.help_scroll = 0;
        if self.show_help_hint {
            self.show_help_hint = false;
            if let Some(store) = &self.store {
                let _ = store.set_setting("help_seen", "1");
            }
        }
    }

    /// Commit any active grid filter input (apply the typed text, leave edit
    /// mode) before focus moves away — mirrors each input's Enter behavior so
    /// Tab can't leave a filter editor active without focus (same class as B17).
    fn commit_filter_editing(&mut self) {
        if self.tab == Tab::Explore && self.explore.preview_filter_editing {
            self.explore.preview_filter_editing = false;
            let buf = self.explore.preview_filter_buf.trim().to_string();
            self.explore.preview_filter = if buf.is_empty() {
                PreviewFilter::None
            } else {
                PreviewFilter::Contains(buf)
            };
            self.reload_preview_filtered();
        }
        if self.tab == Tab::Query && self.query.results_filter_editing {
            self.query.results_filter_editing = false;
            self.query.results_filter = self.query.results_filter_buf.trim().to_string();
            self.query.results_state.select(None);
            self.select_first_results_row();
        }
        if self.tab == Tab::Query && self.query.history_filter_editing {
            self.query.history_filter_editing = false;
            self.query.history_filter = self.query.history_filter_buf.trim().to_string();
        }
    }

    fn handle_export_dialog_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.export_dialog.visible = false;
                self.export_dialog.confirm_overwrite = false;
                self.query.status = "Export cancelled".to_string();
            }
            KeyCode::Enter => self.execute_export(),
            // Tab toggles CSV/JSON (the dialog wins over the global Tab
            // handler, so this is safe). Left/Right stay reserved for cursor
            // movement in the filename — h/l as the toggle would make the
            // filename untypeable (e.g. "schema.csv"), which was a real bug.
            KeyCode::Tab => self.toggle_export_format(),
            KeyCode::Backspace => {
                if self.export_dialog.cursor > 0 {
                    let del_idx = self.export_dialog.cursor - 1;
                    let byte_idx = char_byte_offset(&self.export_dialog.filename, del_idx);
                    self.export_dialog.filename.remove(byte_idx);
                    self.export_dialog.cursor -= 1;
                    self.export_dialog.confirm_overwrite = false;
                }
            }
            KeyCode::Left => {
                self.export_dialog.cursor = self.export_dialog.cursor.saturating_sub(1);
            }
            KeyCode::Right => {
                let len = self.export_dialog.filename.chars().count();
                self.export_dialog.cursor = (self.export_dialog.cursor + 1).min(len);
            }
            KeyCode::Home => {
                self.export_dialog.cursor = 0;
            }
            KeyCode::End => {
                self.export_dialog.cursor = self.export_dialog.filename.chars().count();
            }
            KeyCode::Char(c) => {
                let byte_idx =
                    char_byte_offset(&self.export_dialog.filename, self.export_dialog.cursor);
                self.export_dialog.filename.insert(byte_idx, c);
                self.export_dialog.cursor += 1;
                self.export_dialog.confirm_overwrite = false;
            }
            _ => {}
        }
    }

    fn toggle_export_format(&mut self) {
        let new_format = self.export_dialog.format.toggle();
        self.export_dialog.format = new_format;
        let stem = self
            .export_dialog
            .filename
            .rsplit_once('.')
            .map(|(s, _)| s)
            .unwrap_or(&self.export_dialog.filename)
            .to_string();
        self.export_dialog.filename = format!("{stem}.{}", new_format.extension());
        self.export_dialog.cursor = self.export_dialog.filename.chars().count();
        self.export_dialog.confirm_overwrite = false;
    }

    /// Writes the export, unless the target file already exists and this is
    /// the first `Enter` on it (9) — in that case the dialog stays open with
    /// `confirm_overwrite` set, and a second `Enter` is required to proceed.
    fn execute_export(&mut self) {
        let filename = self.export_dialog.filename.trim().to_string();
        if filename.is_empty() {
            self.export_dialog.visible = false;
            self.query.status = "Export cancelled — empty filename".to_string();
            return;
        }
        if !self.export_dialog.confirm_overwrite && std::path::Path::new(&filename).exists() {
            self.export_dialog.confirm_overwrite = true;
            return;
        }
        self.export_dialog.visible = false;

        let format = self.export_dialog.format;
        // Streaming exports (StreamQuery) can fail partway through, leaving
        // a partial file — tracked so an error, including a cancellation,
        // triggers a best-effort cleanup below; a fully in-memory export
        // (InMemory) writes its file in one shot with no SQL involved, so it
        // gets neither a guard nor cleanup.
        let mut is_stream_export = false;
        let result = match &self.export_dialog.source {
            ExportSource::StreamQuery(sql) => match &self.db {
                Some(db) => {
                    is_stream_export = true;
                    // (B5) Esc/Ctrl+C during this synchronous streaming
                    // export interrupts it, same as run_query/ANALYZE/COUNT
                    // — export previously ran unguarded.
                    let _interrupt_guard = crate::db::QueryInterruptGuard::new(&db.conn);
                    crate::export::export_query_to_file(db, sql, format, &filename)
                }
                None => Err(anyhow::anyhow!("No database open")),
            },
            ExportSource::InMemory => match &self.query.results {
                Some(Ok(res)) => crate::export::export_in_memory_to_file(res, format, &filename),
                _ => Err(anyhow::anyhow!("No results to export")),
            },
        };

        match result {
            Ok(count) => {
                let abs_path = std::fs::canonicalize(&filename)
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| filename.clone());
                let msg = format!(
                    "Exported {count} row{} to {abs_path}",
                    if count == 1 { "" } else { "s" }
                );
                self.query.status = msg.clone();
                self.set_status(msg);
            }
            Err(e) => {
                if is_stream_export {
                    // Best-effort cleanup: a streaming export that failed
                    // partway (including cancellation) may have already
                    // written a partial file — never leave a half-written
                    // export behind.
                    let _ = std::fs::remove_file(&filename);
                }
                // Only a StreamQuery export runs any SQL, so only it can
                // ever produce an interrupt error — checked unconditionally
                // regardless, since it's harmless (never true) for InMemory.
                let msg = if crate::db::is_interrupt_error(&e) {
                    "Export cancelled".to_string()
                } else {
                    format!("Export failed: {e}")
                };
                self.query.status = msg.clone();
                self.set_status(msg);
            }
        }
    }

    fn handle_topbar(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('e') | KeyCode::Char('E') => {
                self.tab = Tab::Explore;
                self.focus = Focus::ModeContent;
                self.set_first_subpane();
            }
            KeyCode::Char('q') | KeyCode::Char('Q') => {
                self.tab = Tab::Query;
                self.focus = Focus::ModeContent;
                self.set_first_subpane();
            }
            KeyCode::Char('i') | KeyCode::Char('I') => {
                self.tab = Tab::Settings;
                self.focus = Focus::ModeContent;
                self.set_first_subpane();
            }
            KeyCode::Enter => {
                self.focus = Focus::ModeContent;
            }
            _ => {}
        }
    }

    fn delegate_key(&mut self, key: KeyEvent) -> bool {
        match self.tab {
            Tab::Explore => self.handle_explore(key),
            Tab::Query => self.handle_query(key),
            Tab::Settings => self.handle_settings(key),
        }
    }

    fn advance_subpane(&mut self) -> bool {
        match self.tab {
            Tab::Explore => match self.explore.focus {
                ExplorePanel::Sidebar => {
                    self.explore.focus = ExplorePanel::Detail;
                    true
                }
                ExplorePanel::Detail => false,
            },
            Tab::Query => match self.query.focus {
                QueryPanel::Editor => {
                    self.query.focus = QueryPanel::Results;
                    true
                }
                QueryPanel::Results => false,
                QueryPanel::History => {
                    // Close history overlay before handing focus to TopBar
                    self.query.focus = QueryPanel::Editor;
                    false
                }
            },
            Tab::Settings => false,
        }
    }

    fn retreat_subpane(&mut self) -> bool {
        match self.tab {
            Tab::Explore => match self.explore.focus {
                ExplorePanel::Detail => {
                    self.explore.focus = ExplorePanel::Sidebar;
                    true
                }
                ExplorePanel::Sidebar => false,
            },
            Tab::Query => match self.query.focus {
                QueryPanel::Results | QueryPanel::History => {
                    self.query.focus = QueryPanel::Editor;
                    true
                }
                QueryPanel::Editor => false,
            },
            Tab::Settings => false,
        }
    }

    fn set_first_subpane(&mut self) {
        match self.tab {
            Tab::Explore => self.explore.focus = ExplorePanel::Sidebar,
            Tab::Query => self.query.focus = QueryPanel::Editor,
            Tab::Settings => {}
        }
    }

    fn set_last_subpane(&mut self) {
        match self.tab {
            Tab::Explore => self.explore.focus = ExplorePanel::Detail,
            Tab::Query => self.query.focus = QueryPanel::Results,
            Tab::Settings => {}
        }
    }
}
