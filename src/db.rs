use crate::types::{
    BLOB_PREFIX_CAP, CellValue, ColumnInfo, ColumnStats, ForeignKey, IndexInfo, PragmaInfo,
    PreviewFilter, QueryResult, SortDir, StorageStats, TableInfo, TableStats, VersionInfo,
};
use anyhow::Result;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use std::io::{Read, Seek, SeekFrom};

/// Quote a SQL identifier for interpolation into a query, doubling any embedded
/// double-quotes. Returns the identifier wrapped in `"..."`.
pub fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The 16-byte magic header every non-empty SQLite database file starts with.
const SQLITE_MAGIC_HEADER: &[u8; 16] = b"SQLite format 3\0";

/// True if `path` looks like a SQLite database: either a legitimate 0-byte
/// file (a brand-new, schema-less database — SQLite itself treats these as
/// valid) or a file starting with the SQLite magic header. False for anything
/// else, including files too short to contain the header.
fn looks_like_sqlite_file(path: &str) -> bool {
    let metadata = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(_) => return false,
    };
    if metadata.len() == 0 {
        return true;
    }
    let mut buf = [0u8; 16];
    match std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut buf)) {
        Ok(()) => &buf == SQLITE_MAGIC_HEADER,
        Err(_) => false,
    }
}

/// One event emitted while streaming a query's results via `stream_query`:
/// the column header (emitted once, first) or a single row's cells (emitted
/// once per row). Lets callers write CSV/JSON/TSV incrementally without ever
/// holding the full result set in memory.
pub enum StreamEvent<'a> {
    Header(&'a [String]),
    Row(&'a [CellValue]),
}

/// Materialize one `rusqlite::Row` into typed `CellValue`s. Shared by
/// `execute_query` (collects all rows) and `stream_query` (one row at a time).
fn row_to_cells(row: &rusqlite::Row<'_>, col_count: usize) -> Vec<CellValue> {
    let mut values = Vec::with_capacity(col_count);
    for i in 0..col_count {
        let cell = match row.get_ref(i) {
            Ok(ValueRef::Null) => CellValue::Null,
            Ok(ValueRef::Integer(n)) => CellValue::Integer(n),
            Ok(ValueRef::Real(f)) => CellValue::Real(f),
            Ok(ValueRef::Text(t)) => CellValue::Text(String::from_utf8_lossy(t).into_owned()),
            Ok(ValueRef::Blob(b)) => CellValue::Blob {
                len: b.len(),
                prefix: b.iter().take(BLOB_PREFIX_CAP).copied().collect(),
            },
            Err(_) => CellValue::Text("ERR".to_string()),
        };
        values.push(cell);
    }
    values
}

/// True if `err` wraps a SQLite interrupt (raised by
/// `InterruptHandle::interrupt()` — see `QueryInterruptGuard`), identified by
/// its typed `ErrorCode::OperationInterrupted` rather than by matching
/// message text — a substring match on "interrupt" previously misfired on
/// unrelated errors that happen to mention the word (e.g. `no such table:
/// interrupted_jobs`). Used to turn a user-cancelled query into a calm
/// "Query cancelled" status instead of a scary raw error (B5).
pub fn is_interrupt_error(err: &anyhow::Error) -> bool {
    matches!(
        err.downcast_ref::<rusqlite::Error>(),
        Some(rusqlite::Error::SqliteFailure(e, _))
            if e.code == rusqlite::ErrorCode::OperationInterrupted
    )
}

/// Watches for Esc/Ctrl+C while a synchronous, blocking `Database` call runs
/// on the main thread, and asks SQLite to abort it via
/// `Connection::get_interrupt_handle` (B5).
///
/// Queries run synchronously on the UI thread; while one executes, the main
/// loop is *not* in `event::poll`/`event::read` (execution happens between
/// draws, via `pending_query`/`pending_work` — see `main.rs`), so without
/// this, Ctrl+C and every other key are simply dead until the query returns
/// on its own. Construction spawns a short-lived watcher thread that polls
/// `crossterm::event` every 50ms; on Esc or Ctrl+C it calls `.interrupt()`
/// (which makes the in-flight `rusqlite` call return an error whose message
/// contains "interrupted") and stops. Any *other* key/event the watcher reads
/// while armed is simply consumed and dropped — stray typing during a
/// running query is lost, an acceptable trade for making cancellation
/// possible at all.
///
/// `Drop` sets the stop flag and joins the thread, so the watcher never
/// outlives the call it was guarding (at most one more ~50ms poll cycle).
/// Safe to construct even when nothing is listening on stdin (tests, CI) —
/// it just polls until dropped.
pub struct QueryInterruptGuard {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl QueryInterruptGuard {
    pub fn new(conn: &Connection) -> Self {
        let interrupt_handle = conn.get_interrupt_handle();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_thread = std::sync::Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
            while !stop_thread.load(std::sync::atomic::Ordering::Relaxed) {
                match event::poll(std::time::Duration::from_millis(50)) {
                    Ok(true) => {
                        if let Ok(Event::Key(key)) = event::read() {
                            let is_cancel = key.kind != KeyEventKind::Release
                                && (key.code == KeyCode::Esc
                                    || (key.code == KeyCode::Char('c')
                                        && key.modifiers.contains(KeyModifiers::CONTROL)));
                            if is_cancel {
                                interrupt_handle.interrupt();
                                break;
                            }
                        }
                    }
                    Ok(false) => {}
                    Err(_) => break,
                }
            }
        });
        Self {
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for QueryInterruptGuard {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[derive(Debug)]
pub struct Database {
    pub conn: Connection,
    pub path: String,
}

impl Database {
    /// Open an existing SQLite database file. Never creates a file — a missing
    /// path gives a clean "file does not exist" error (B2), and a file that
    /// doesn't start with the SQLite magic header gives "not a SQLite
    /// database" instead of a cryptic rusqlite error.
    ///
    /// `readonly` opens with `SQLITE_OPEN_READ_ONLY` instead of
    /// `SQLITE_OPEN_READ_WRITE` — any write attempt then fails with SQLite's
    /// own "attempt to write a readonly database" error. This is a
    /// process-wide session choice (`true` unless the `--write` CLI flag was
    /// passed — read-only is the default), applied to every open, not just
    /// the first.
    pub fn open(path: &str, readonly: bool) -> Result<Self> {
        if !std::path::Path::new(path).exists() {
            return Err(anyhow::anyhow!("file does not exist"));
        }
        if !looks_like_sqlite_file(path) {
            return Err(anyhow::anyhow!("not a SQLite database"));
        }
        let mode_flag = if readonly {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        } else {
            OpenFlags::SQLITE_OPEN_READ_WRITE
        };
        let flags = mode_flag | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI;
        let conn = Connection::open_with_flags(path, flags)?;
        Ok(Self {
            conn,
            path: path.to_string(),
        })
    }

    pub fn get_tables(&self) -> Result<Vec<TableInfo>> {
        let mut stmt = self.conn.prepare(
            "SELECT name, type FROM sqlite_master \
             WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%' \
             ORDER BY type DESC, name ASC",
        )?;
        let tables = stmt
            .query_map([], |row| {
                Ok(TableInfo {
                    name: row.get(0)?,
                    table_type: row.get(1)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(tables)
    }

    /// `table_xinfo` rather than the older `table_info`: same first six
    /// columns (cid, name, type, notnull, dflt_value, pk), plus a seventh
    /// `hidden` column `table_info` doesn't have at all — 0 normal, 1 a
    /// virtual-table hidden column, 2/3 a `GENERATED ALWAYS AS (...)
    /// VIRTUAL`/`STORED` column (see `ColumnKind`). Callers downstream
    /// (autocomplete's column cache, the preview filter's CAST list, column
    /// stats) all keep working unchanged — generated columns are ordinary,
    /// readable columns as far as `SELECT`/`WHERE`/aggregate SQL is concerned.
    pub fn get_columns(&self, table: &str) -> Result<Vec<ColumnInfo>> {
        let sql = format!("PRAGMA table_xinfo({})", quote_ident(table));
        let mut stmt = self.conn.prepare(&sql)?;
        let cols = stmt
            .query_map([], |row| {
                let hidden: i32 = row.get(6)?;
                Ok(ColumnInfo {
                    name: row.get(1)?,
                    col_type: row.get(2)?,
                    not_null: row.get::<_, i32>(3)? != 0,
                    default_value: row.get(4)?,
                    primary_key: row.get::<_, i32>(5)? != 0,
                    kind: crate::types::ColumnKind::from_hidden(hidden),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(cols)
    }

    pub fn preview_table(&self, table: &str, limit: usize) -> Result<QueryResult> {
        let sql = format!("SELECT * FROM {} LIMIT {}", quote_ident(table), limit);
        self.execute_query(&sql)
    }

    /// Build the `SELECT * FROM table [WHERE ...] [ORDER BY ... NULLS LAST]`
    /// SQL (no `LIMIT`) plus its bind parameters for a filtered/sorted
    /// preview (2c/2d) — shared by `preview_table_filtered` (which appends
    /// its own `LIMIT`) and `fetch_preview_blob` (9, which instead steps to a
    /// single row via `blob_at_row`). `PreviewFilter::Contains` matches
    /// `CAST(col AS TEXT) LIKE '%...%'` OR-ed across every column;
    /// `PreviewFilter::Eq` matches one column exactly (the FK-jump preset
    /// filter). Both are parameter-bound, never string-interpolated. The
    /// `ORDER BY` (when sorting) always appends `NULLS LAST` — SQLite's
    /// default puts NULLs first in `ASC` order, which would otherwise
    /// disagree with the client-side Results sort (`compare_cells_for_sort`),
    /// which always sorts NULLs last in both directions.
    fn build_preview_sql(
        &self,
        table: &str,
        filter: &PreviewFilter,
        sort: Option<(&str, SortDir)>,
    ) -> Result<(String, Vec<String>)> {
        let quoted_table = quote_ident(table);
        let mut sql = format!("SELECT * FROM {quoted_table}");
        let mut bind_params: Vec<String> = vec![];

        match filter {
            PreviewFilter::None => {}
            PreviewFilter::Contains(text) => {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    let columns = self.get_columns(table)?;
                    if !columns.is_empty() {
                        let clauses: Vec<String> = columns
                            .iter()
                            .map(|c| format!("CAST({} AS TEXT) LIKE ?", quote_ident(&c.name)))
                            .collect();
                        sql.push_str(" WHERE (");
                        sql.push_str(&clauses.join(" OR "));
                        sql.push(')');
                        let pattern = format!("%{trimmed}%");
                        bind_params = std::iter::repeat_n(pattern, columns.len()).collect();
                    }
                }
            }
            PreviewFilter::Eq { column, value } => {
                sql.push_str(&format!(" WHERE {} = ?", quote_ident(column)));
                bind_params.push(value.clone());
            }
        }

        if let Some((col, dir)) = sort {
            sql.push_str(&format!(
                " ORDER BY {} {} NULLS LAST",
                quote_ident(col),
                dir.as_sql()
            ));
        }

        Ok((sql, bind_params))
    }

    /// Preview a table with an optional filter and/or sort applied server-side
    /// (2c/2d) — the preview only ever holds `limit` rows, so filtering must
    /// happen in SQL, not client-side.
    pub fn preview_table_filtered(
        &self,
        table: &str,
        limit: usize,
        filter: &PreviewFilter,
        sort: Option<(&str, SortDir)>,
    ) -> Result<QueryResult> {
        let (mut sql, bind_params) = self.build_preview_sql(table, filter, sort)?;
        sql.push_str(&format!(" LIMIT {limit}"));

        let mut stmt = self.conn.prepare(&sql)?;
        let columns: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
        let col_count = columns.len();

        let rows = stmt
            .query_map(rusqlite::params_from_iter(bind_params.iter()), |row| {
                Ok(row_to_cells(row, col_count))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(QueryResult { columns, rows })
    }

    /// Step `rows` (already executing `sql` with `params` bound) to the
    /// `row_idx`-th row (0-based) and read column `col_idx`'s raw bytes as a
    /// full, untruncated blob (9) — recovers a blob whose in-memory
    /// `CellValue::Blob` was capped at `BLOB_PREFIX_CAP`. `sql` must not
    /// already be wrapped in `LIMIT`/`OFFSET`; this steps to the row via the
    /// row cursor instead of a SQL-level window, so it works regardless of
    /// `sql`'s own shape (including one that already has its own `ORDER BY`).
    fn blob_at_row(
        &self,
        sql: &str,
        params: &[&dyn rusqlite::ToSql],
        row_idx: usize,
        col_idx: usize,
    ) -> Result<Vec<u8>> {
        let mut stmt = self.conn.prepare(sql)?;
        let mut rows = stmt.query(rusqlite::params_from_iter(params.iter()))?;
        for _ in 0..row_idx {
            if rows.next()?.is_none() {
                return Err(anyhow::anyhow!("row {row_idx} not found"));
            }
        }
        let row = rows
            .next()?
            .ok_or_else(|| anyhow::anyhow!("row {row_idx} not found"))?;
        match row.get_ref(col_idx)? {
            ValueRef::Blob(b) => Ok(b.to_vec()),
            ValueRef::Null => Err(anyhow::anyhow!("value is NULL, not a blob")),
            _ => Err(anyhow::anyhow!("value is not a blob")),
        }
    }

    /// Re-fetch a full blob from a plain, already-executable SELECT with no
    /// bind parameters (9) — used for Query > Results cells backed by
    /// `original_sql` (only ever called when `paginatable`, i.e. a plain
    /// confirmed `SELECT`).
    pub fn fetch_blob_from_query(
        &self,
        sql: &str,
        row_idx: usize,
        col_idx: usize,
    ) -> Result<Vec<u8>> {
        self.blob_at_row(sql, &[], row_idx, col_idx)
    }

    /// Re-fetch a full blob from the Preview grid, rebuilding the same
    /// `(table, filter, sort)` query `preview_table_filtered` would run (9)
    /// — the preview only ever holds `BLOB_PREFIX_CAP`-truncated bytes in
    /// memory.
    pub fn fetch_preview_blob(
        &self,
        table: &str,
        filter: &PreviewFilter,
        sort: Option<(&str, SortDir)>,
        row_idx: usize,
        col_idx: usize,
    ) -> Result<Vec<u8>> {
        let (sql, bind_params) = self.build_preview_sql(table, filter, sort)?;
        let params: Vec<&dyn rusqlite::ToSql> = bind_params
            .iter()
            .map(|p| p as &dyn rusqlite::ToSql)
            .collect();
        self.blob_at_row(&sql, &params, row_idx, col_idx)
    }

    pub fn execute_query(&self, query: &str) -> Result<QueryResult> {
        let mut stmt = self.conn.prepare(query)?;
        let columns: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
        let col_count = columns.len();

        let rows = stmt
            .query_map([], |row| Ok(row_to_cells(row, col_count)))?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(QueryResult { columns, rows })
    }

    /// Execute `query` and invoke `on_event` once for the header and once per
    /// row, never materializing more than one row's cells at a time. Returns
    /// the number of data rows streamed. Used for clipboard "copy all" (1b)
    /// and full-result export (1c) — callers must not wrap `query` in
    /// LIMIT/OFFSET.
    pub fn stream_query(
        &self,
        query: &str,
        mut on_event: impl FnMut(StreamEvent) -> Result<()>,
    ) -> Result<usize> {
        let mut stmt = self.conn.prepare(query)?;
        let columns: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
        on_event(StreamEvent::Header(&columns))?;
        let col_count = columns.len();

        let mut rows = stmt.query([])?;
        let mut count = 0usize;
        while let Some(row) = rows.next()? {
            let cells = row_to_cells(row, col_count);
            on_event(StreamEvent::Row(&cells))?;
            count += 1;
        }
        Ok(count)
    }

    pub fn file_size(&self) -> Option<u64> {
        std::fs::metadata(&self.path).ok().map(|m| m.len())
    }

    /// Exact row count for a table (or view). Runs `SELECT COUNT(*)` — a full
    /// table scan on tables lacking an index-covered count. Only call this on
    /// explicit user request (e.g. the `#` key), never on every selection.
    pub fn row_count(&self, table: &str) -> Option<u64> {
        let sql = format!("SELECT COUNT(*) FROM {}", quote_ident(table));
        self.conn
            .query_row(&sql, [], |r| r.get::<_, i64>(0))
            .ok()
            .map(|n| n as u64)
    }

    /// Cheap, tiered row-count *estimate* for a table, safe to call on every
    /// sidebar selection. Returns `(estimate, exact)`; `exact` is only ever
    /// `true` if a future tier can guarantee it (currently always `false` —
    /// use `row_count` for a real count).
    ///
    /// Tiers: (1) `sqlite_stat1`, if ANALYZE has already been run; (2)
    /// `max(rowid)` for rowid tables, a fast upper-bound estimate; (3) unknown.
    pub fn row_count_estimate(&self, table: &str) -> (Option<u64>, bool) {
        if let Some(n) = self.read_stat1_rows(table) {
            return (Some(n), false);
        }
        let sql = format!("SELECT max(rowid) FROM {}", quote_ident(table));
        if let Ok(Some(n)) = self
            .conn
            .query_row(&sql, [], |r| r.get::<_, Option<i64>>(0))
        {
            return (Some(n as u64), false);
        }
        (None, false)
    }

    pub fn get_pragmas(&self) -> Vec<PragmaInfo> {
        const SCALAR_PRAGMAS: &[&str] = &[
            "journal_mode",
            "page_size",
            "page_count",
            "cache_size",
            "encoding",
            "foreign_keys",
            "auto_vacuum",
            "synchronous",
            "temp_store",
            "wal_autocheckpoint",
            "busy_timeout",
            "freelist_count",
            "max_page_count",
            "mmap_size",
            "secure_delete",
            "recursive_triggers",
        ];
        SCALAR_PRAGMAS
            .iter()
            .filter_map(|name| {
                let sql = format!("PRAGMA {name}");
                self.conn
                    .query_row(&sql, [], |row| row.get::<_, rusqlite::types::Value>(0))
                    .ok()
                    .map(|value| {
                        let value_str = match value {
                            rusqlite::types::Value::Null => String::new(),
                            rusqlite::types::Value::Integer(n) => n.to_string(),
                            rusqlite::types::Value::Real(f) => f.to_string(),
                            rusqlite::types::Value::Text(s) => s,
                            rusqlite::types::Value::Blob(_) => "<blob>".to_string(),
                        };
                        PragmaInfo {
                            name: name.to_string(),
                            value: value_str,
                        }
                    })
            })
            .collect()
    }

    /// Gather storage and analysis stats for a table (or view).
    ///
    /// For tables: queries dbstat for page/payload/unused counts and sqlite_stat1 for
    /// the analyzed row count (never writes — see `analyze_table` for an explicit,
    /// confirm-gated ANALYZE). For views: only index count is returned (no physical
    /// storage to measure).
    pub fn get_table_stats(&self, table: &str, is_view: bool) -> TableStats {
        let index_names = self.get_index_names(table);

        if is_view {
            return TableStats {
                storage: None,
                index_names,
                analyzed_rows: None,
            };
        }

        let analyzed_rows = self.read_stat1_rows(table);

        // dbstat aggregate (UX-G): `None` when the query itself fails — most
        // commonly because the vtable isn't compiled into this SQLite build
        // — rather than pretending it returned real zeros. `analyzed_rows`
        // above doesn't depend on dbstat, so it's still shown either way.
        let storage = self
            .conn
            .query_row(
                "SELECT count(*), sum(payload), sum(unused) FROM dbstat WHERE name = ?1",
                [table],
                |r| {
                    Ok(StorageStats {
                        page_count: r.get::<_, i64>(0).unwrap_or(0) as u64,
                        payload_bytes: r.get::<_, i64>(1).unwrap_or(0) as u64,
                        unused_bytes: r.get::<_, i64>(2).unwrap_or(0) as u64,
                    })
                },
            )
            .ok();

        TableStats {
            storage,
            index_names,
            analyzed_rows,
        }
    }

    /// Explicitly run `ANALYZE` on a table, populating/refreshing its
    /// `sqlite_stat1` entry. This writes to the database file — callers must
    /// gate it behind user confirmation.
    pub fn analyze_table(&self, table: &str) -> Result<()> {
        let sql = format!("ANALYZE {}", quote_ident(table));
        self.conn.execute(&sql, [])?;
        Ok(())
    }

    /// Read the row count from sqlite_stat1 for a table (any index entry will do —
    /// the first number in every stat string is the table's row count).
    fn read_stat1_rows(&self, table: &str) -> Option<u64> {
        let stat: rusqlite::Result<String> = self.conn.query_row(
            "SELECT stat FROM sqlite_stat1 WHERE tbl = ?1 LIMIT 1",
            [table],
            |r| r.get(0),
        );
        match stat {
            Ok(s) => s.split_whitespace().next()?.parse::<u64>().ok(),
            Err(_) => None,
        }
    }

    /// Return the names of all indexes on a table (includes auto-indexes).
    fn get_index_names(&self, table: &str) -> Vec<String> {
        let mut stmt = match self.conn.prepare(
            "SELECT name FROM sqlite_master WHERE type='index' AND tbl_name=?1 ORDER BY name",
        ) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        match stmt.query_map([table], |r| r.get::<_, String>(0)) {
            Ok(rows) => rows.filter_map(|r| r.ok()).collect(),
            Err(_) => vec![],
        }
    }

    /// Return detailed information about all indexes on a table.
    pub fn get_index_info(&self, table: &str) -> Vec<IndexInfo> {
        let list_sql = format!("PRAGMA index_list({})", quote_ident(table));
        let mut list_stmt = match self.conn.prepare(&list_sql) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        let index_rows: Vec<(String, bool, bool)> = match list_stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(1)?,   // name
                row.get::<_, i32>(2)? != 0, // unique
                row.get::<_, i32>(4)? != 0, // partial
            ))
        }) {
            Ok(iter) => iter.filter_map(|r| r.ok()).collect(),
            Err(_) => return vec![],
        };

        index_rows
            .into_iter()
            .map(|(name, unique, partial)| {
                // Fetch column names for this index
                let col_sql = format!("PRAGMA index_info({})", quote_ident(&name));
                let columns: Vec<String> = self
                    .conn
                    .prepare(&col_sql)
                    .ok()
                    .and_then(|mut s| {
                        s.query_map([], |row| row.get::<_, Option<String>>(2))
                            .ok()
                            .map(|iter| {
                                iter.filter_map(|r| r.ok())
                                    .map(|opt| opt.unwrap_or_else(|| "<expr>".to_string()))
                                    .collect()
                            })
                    })
                    .unwrap_or_default();

                // Fetch DDL sql for this index
                let sql: Option<String> = self
                    .conn
                    .query_row(
                        "SELECT sql FROM sqlite_master WHERE type='index' AND name=?1",
                        [&name],
                        |row| row.get(0),
                    )
                    .ok()
                    .flatten();

                IndexInfo {
                    name,
                    columns,
                    unique,
                    partial,
                    sql,
                }
            })
            .collect()
    }

    /// Return the DDL sql for any object in sqlite_master by name.
    pub fn get_object_sql(&self, name: &str) -> Option<String> {
        self.conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE name = ?1",
                [name],
                |row| row.get::<_, Option<String>>(0),
            )
            .ok()
            .flatten()
    }

    /// Return the names of all triggers in the database.
    pub fn get_triggers(&self) -> Vec<String> {
        let mut stmt = match self
            .conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'trigger' ORDER BY name")
        {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        match stmt.query_map([], |r| r.get::<_, String>(0)) {
            Ok(rows) => rows.filter_map(|r| r.ok()).collect(),
            Err(_) => vec![],
        }
    }

    /// Return all foreign keys defined on a table.
    pub fn get_foreign_keys(&self, table: &str) -> Vec<ForeignKey> {
        let sql = format!("PRAGMA foreign_key_list({})", quote_ident(table));
        let mut stmt = match self.conn.prepare(&sql) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        match stmt.query_map([], |row| {
            Ok(ForeignKey {
                to_table: row.get::<_, String>(2)?,
                from_column: row.get::<_, String>(3)?,
                to_column: row.get::<_, String>(4)?,
            })
        }) {
            Ok(rows) => rows.filter_map(|r| r.ok()).collect(),
            Err(_) => vec![],
        }
    }

    /// Compute per-column stats (distinct count, null count, min, max) for the given table.
    /// `COUNT(*)` is computed once for the whole table, not once per column.
    pub fn get_column_stats(&self, table: &str, columns: &[ColumnInfo]) -> Vec<ColumnStats> {
        let quoted_table = quote_ident(table);

        let total: i64 = self
            .conn
            .query_row(&format!("SELECT COUNT(*) FROM {quoted_table}"), [], |r| {
                r.get(0)
            })
            .unwrap_or(0);

        columns
            .iter()
            .map(|col| {
                let quoted_col = quote_ident(&col.name);
                let sql = format!(
                    "SELECT COUNT(DISTINCT {col}), COUNT(*) - COUNT({col}), \
                     MIN({col}), MAX({col}) FROM {tbl}",
                    col = quoted_col,
                    tbl = quoted_table,
                );
                let result = self.conn.query_row(&sql, [], |row| {
                    let distinct: i64 = row.get(0).unwrap_or(0);
                    let nulls: i64 = row.get(1).unwrap_or(0);
                    let min_val: Option<rusqlite::types::Value> = row.get(2).ok();
                    let max_val: Option<rusqlite::types::Value> = row.get(3).ok();

                    fn value_to_string(v: Option<rusqlite::types::Value>) -> Option<String> {
                        match v {
                            Some(rusqlite::types::Value::Null) | None => None,
                            Some(rusqlite::types::Value::Integer(n)) => Some(n.to_string()),
                            Some(rusqlite::types::Value::Real(f)) => Some(format!("{f}")),
                            Some(rusqlite::types::Value::Text(s)) => Some(s),
                            Some(rusqlite::types::Value::Blob(b)) => {
                                Some(format!("<blob {} B>", b.len()))
                            }
                        }
                    }

                    Ok((
                        distinct,
                        nulls,
                        value_to_string(min_val),
                        value_to_string(max_val),
                    ))
                });

                match result {
                    Ok((distinct, nulls, min_value, max_value)) => {
                        let null_pct = if total > 0 {
                            (nulls as f64 / total as f64) * 100.0
                        } else {
                            0.0
                        };
                        ColumnStats {
                            column: col.name.clone(),
                            distinct_count: distinct.max(0) as u64,
                            null_count: nulls.max(0) as u64,
                            null_pct,
                            min_value,
                            max_value,
                        }
                    }
                    Err(_) => ColumnStats {
                        column: col.name.clone(),
                        distinct_count: 0,
                        null_count: 0,
                        null_pct: 0.0,
                        min_value: None,
                        max_value: None,
                    },
                }
            })
            .collect()
    }

    /// Read version info: our bundled library version + the version that last wrote the DB file.
    /// The DB file header stores the writer version at bytes 96-99 as a big-endian i32.
    pub fn version_info(&self) -> VersionInfo {
        let lib_ver = rusqlite::version().to_string();
        let lib_num = rusqlite::version_number();

        // Read only bytes 96-99 from the DB file header using seek
        let db_ver = std::fs::File::open(&self.path).ok().and_then(|mut f| {
            f.seek(SeekFrom::Start(96)).ok()?;
            let mut buf = [0u8; 4];
            f.read_exact(&mut buf).ok()?;
            let raw = i32::from_be_bytes(buf);
            if raw > 0 { Some(raw) } else { None }
        });

        let db_ver_string = db_ver.map(|n| {
            format!(
                "{}.{}.{}",
                n / 1_000_000,
                (n % 1_000_000) / 1_000,
                n % 1_000
            )
        });

        VersionInfo {
            library_version: lib_ver,
            db_written_version: db_ver_string,
            newer_than_bundled: db_ver.is_some_and(|v| v > lib_num),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fixture database on disk (Database::open refuses non-file paths, so
    /// in-memory won't do here). Returns the tempdir too — dropping it deletes
    /// the file.
    fn fixture_db(setup_sql: &str) -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("fixture.db");
        let conn = Connection::open(&path).expect("create fixture db");
        conn.execute_batch(setup_sql).expect("fixture schema");
        drop(conn);
        (dir, path.to_string_lossy().into_owned())
    }

    #[test]
    fn readonly_open_allows_select_but_rejects_write() {
        let (_dir, path) = fixture_db(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);
             INSERT INTO t (v) VALUES ('a'), ('b');",
        );
        let db = Database::open(&path, true).expect("readonly open should succeed");

        // SELECT still works.
        let preview = db.preview_table("t", 10).unwrap();
        assert_eq!(preview.rows.len(), 2);

        // INSERT fails — SQLite itself rejects the write.
        let result = db.conn.execute("INSERT INTO t (v) VALUES ('c')", []);
        assert!(result.is_err());
    }

    #[test]
    fn is_interrupt_error_checks_typed_error_code() {
        let interrupted = anyhow::Error::from(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERRUPT),
            Some("interrupted".to_string()),
        ));
        assert!(is_interrupt_error(&interrupted));

        // A message that merely mentions "interrupt" must not be misclassified.
        let unrelated = anyhow::anyhow!("no such table: interrupted_jobs");
        assert!(!is_interrupt_error(&unrelated));

        // A different SQLite error code must not be misclassified either.
        let other_sqlite_error = anyhow::Error::from(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
            Some("database is locked".to_string()),
        ));
        assert!(!is_interrupt_error(&other_sqlite_error));
    }

    #[test]
    fn quote_ident_wraps_and_doubles_embedded_quotes() {
        assert_eq!(quote_ident("users"), "\"users\"");
        assert_eq!(quote_ident("we\"ird"), "\"we\"\"ird\"");
        assert_eq!(quote_ident(""), "\"\"");
    }

    #[test]
    fn open_missing_file_fails_and_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.db");
        let path_str = path.to_string_lossy().into_owned();

        let result = Database::open(&path_str, false);
        assert!(result.is_err());
        assert!(
            result.unwrap_err().to_string().contains("does not exist"),
            "should report a missing file"
        );
        // B2: a viewer must never create the file as a side effect of opening.
        assert!(!path.exists());
    }

    #[test]
    fn open_non_sqlite_file_fails_with_clear_message() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("not_a_db.db");
        std::fs::write(&path, b"definitely not a sqlite file").unwrap();

        let result = Database::open(&path.to_string_lossy(), false);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("not a SQLite database")
        );
    }

    #[test]
    fn open_zero_byte_file_is_a_valid_empty_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty.db");
        std::fs::write(&path, b"").unwrap();

        let db = Database::open(&path.to_string_lossy(), false).expect("0-byte file should open");
        assert!(db.get_tables().unwrap().is_empty());
    }

    #[test]
    fn open_real_db_and_query_a_quote_bearing_identifier() {
        let (_dir, path) = fixture_db(
            r#"CREATE TABLE "we""ird" (id INTEGER PRIMARY KEY, v TEXT);
             INSERT INTO "we""ird" (v) VALUES ('a'), ('b');"#,
        );
        let db = Database::open(&path, false).unwrap();

        // quote_ident round-trip: the quoted name must survive PRAGMA and SELECT.
        let cols = db.get_columns("we\"ird").unwrap();
        assert_eq!(cols.len(), 2);
        assert_eq!(cols[0].name, "id");

        let preview = db.preview_table("we\"ird", 10).unwrap();
        assert_eq!(preview.rows.len(), 2);
    }

    #[test]
    fn row_count_estimate_uses_max_rowid_without_stat1() {
        let (_dir, path) = fixture_db(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);
             INSERT INTO t (v) VALUES ('a'), ('b'), ('c');",
        );
        let db = Database::open(&path, false).unwrap();

        let (estimate, exact) = db.row_count_estimate("t");
        assert_eq!(estimate, Some(3)); // max(rowid) on a fresh sequential table
        assert!(!exact);
    }

    #[test]
    fn row_count_estimate_prefers_stat1_after_analyze() {
        let (_dir, path) = fixture_db(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);
             INSERT INTO t (v) VALUES ('a'), ('b'), ('c');
             CREATE INDEX idx_v ON t(v);
             ANALYZE;
             DELETE FROM t WHERE v = 'c';",
        );
        let db = Database::open(&path, false).unwrap();

        // stat1 still says 3 (stale since the DELETE) — proving the stat1 tier
        // is consulted first rather than max(rowid) (which would now also say
        // 3) or COUNT(*) (which would say 2).
        let (estimate, exact) = db.row_count_estimate("t");
        assert_eq!(estimate, Some(3));
        assert!(!exact);
    }

    #[test]
    fn row_count_estimate_unknown_for_without_rowid_table() {
        let (_dir, path) = fixture_db(
            "CREATE TABLE t (id TEXT PRIMARY KEY, v TEXT) WITHOUT ROWID;
             INSERT INTO t VALUES ('x', 'a');",
        );
        let db = Database::open(&path, false).unwrap();

        // No stat1, no rowid: honest unknown rather than a wrong number.
        let (estimate, exact) = db.row_count_estimate("t");
        assert_eq!(estimate, None);
        assert!(!exact);
    }

    #[test]
    fn get_columns_reports_generated_column_kinds() {
        let (_dir, path) = fixture_db(
            "CREATE TABLE t (
                x INT,
                y INT GENERATED ALWAYS AS (x + 1) VIRTUAL,
                z INT GENERATED ALWAYS AS (x + 2) STORED
             );",
        );
        let db = Database::open(&path, false).unwrap();

        let cols = db.get_columns("t").unwrap();
        assert_eq!(cols.len(), 3);
        assert_eq!(cols[0].name, "x");
        assert_eq!(cols[0].kind, crate::types::ColumnKind::Normal);
        assert_eq!(cols[1].name, "y");
        assert_eq!(cols[1].kind, crate::types::ColumnKind::GeneratedVirtual);
        assert_eq!(cols[2].name, "z");
        assert_eq!(cols[2].kind, crate::types::ColumnKind::GeneratedStored);
    }

    #[test]
    fn stream_query_emits_header_then_rows_in_order() {
        let (_dir, path) = fixture_db(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);
             INSERT INTO t (v) VALUES ('a'), (NULL);",
        );
        let db = Database::open(&path, false).unwrap();

        let mut header: Vec<String> = vec![];
        let mut rows: Vec<Vec<CellValue>> = vec![];
        let count = db
            .stream_query("SELECT * FROM t ORDER BY id", |event| {
                match event {
                    StreamEvent::Header(cols) => header = cols.to_vec(),
                    StreamEvent::Row(cells) => rows.push(cells.to_vec()),
                }
                Ok(())
            })
            .unwrap();

        assert_eq!(header, vec!["id", "v"]);
        assert_eq!(count, 2);
        assert_eq!(rows[0][1], CellValue::Text("a".to_string()));
        assert_eq!(rows[1][1], CellValue::Null);
    }

    #[test]
    fn fetch_blob_from_query_returns_full_untruncated_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("blob_fixture.db");
        let big_blob: Vec<u8> = (0..(BLOB_PREFIX_CAP * 3))
            .map(|i| (i % 256) as u8)
            .collect();
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY, data BLOB)")
                .unwrap();
            conn.execute(
                "INSERT INTO t (data) VALUES (?1)",
                rusqlite::params![big_blob],
            )
            .unwrap();
        }
        let db = Database::open(&path.to_string_lossy(), false).unwrap();

        // Sanity: the in-memory preview really does truncate this blob.
        let preview = db.preview_table("t", 10).unwrap();
        let CellValue::Blob { len, prefix } = &preview.rows[0][1] else {
            panic!("expected a blob cell");
        };
        assert_eq!(*len, big_blob.len());
        assert!(prefix.len() < big_blob.len());

        // The full re-fetch must return every byte, not just the cached prefix.
        let full = db.fetch_blob_from_query("SELECT * FROM t", 0, 1).unwrap();
        assert_eq!(full.len(), big_blob.len());
        assert_eq!(full, big_blob);
    }

    #[test]
    fn fetch_preview_blob_matches_filter_and_sort() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("blob_fixture2.db");
        let blob_a: Vec<u8> = vec![1u8; BLOB_PREFIX_CAP + 10];
        let blob_b: Vec<u8> = vec![2u8; BLOB_PREFIX_CAP + 20];
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY, tag TEXT, data BLOB)")
                .unwrap();
            conn.execute(
                "INSERT INTO t (tag, data) VALUES ('a', ?1), ('b', ?2)",
                rusqlite::params![blob_a, blob_b],
            )
            .unwrap();
        }
        let db = Database::open(&path.to_string_lossy(), false).unwrap();

        // Filtered to just tag='b', column 2 (data) of the single matching row.
        let filter = PreviewFilter::Eq {
            column: "tag".to_string(),
            value: "b".to_string(),
        };
        let full = db
            .fetch_preview_blob("t", &filter, None, 0, 2)
            .expect("filtered fetch should find the matching row");
        assert_eq!(full, blob_b);
    }

    /// Fixture for the `Contains`-filter tests (7): a quote-bearing column
    /// name (exercises `quote_ident`) alongside an INTEGER column, so a
    /// `Contains` match can be verified via both a text and a `CAST(... AS
    /// TEXT)` numeric match.
    fn contains_filter_fixture() -> (tempfile::TempDir, String) {
        fixture_db(
            r#"CREATE TABLE t (id INTEGER PRIMARY KEY, "we""ird" TEXT, n INTEGER);
             INSERT INTO t ("we""ird", n) VALUES ('hello world', 12345), ('nope', 999), ('also nope', 42);"#,
        )
    }

    #[test]
    fn preview_filtered_contains_matches_any_column_including_cast_integer() {
        let (_dir, path) = contains_filter_fixture();
        let db = Database::open(&path, false).unwrap();

        // Matches via the quote-bearing text column.
        let by_text = db
            .preview_table_filtered("t", 10, &PreviewFilter::Contains("hello".to_string()), None)
            .unwrap();
        assert_eq!(by_text.rows.len(), 1);

        // Matches via the INTEGER column, cast to text.
        let by_int = db
            .preview_table_filtered("t", 10, &PreviewFilter::Contains("234".to_string()), None)
            .unwrap();
        assert_eq!(by_int.rows.len(), 1);

        // No match at all.
        let none = db
            .preview_table_filtered(
                "t",
                10,
                &PreviewFilter::Contains("nonexistent".to_string()),
                None,
            )
            .unwrap();
        assert!(none.rows.is_empty());
    }

    #[test]
    fn preview_filtered_contains_whitespace_only_applies_no_filter() {
        let (_dir, path) = contains_filter_fixture();
        let db = Database::open(&path, false).unwrap();

        let res = db
            .preview_table_filtered("t", 10, &PreviewFilter::Contains("   ".to_string()), None)
            .unwrap();
        assert_eq!(res.rows.len(), 3); // all rows, unfiltered
    }

    #[test]
    fn preview_filtered_sort_desc_orders_rows_and_nulls_last_both_directions() {
        let (_dir, path) = fixture_db(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, v INTEGER);
             INSERT INTO t (v) VALUES (2), (NULL), (1), (3);",
        );
        let db = Database::open(&path, false).unwrap();

        let asc = db
            .preview_table_filtered("t", 10, &PreviewFilter::None, Some(("v", SortDir::Asc)))
            .unwrap();
        let asc_vals: Vec<CellValue> = asc.rows.iter().map(|r| r[1].clone()).collect();
        assert_eq!(
            asc_vals,
            vec![
                CellValue::Integer(1),
                CellValue::Integer(2),
                CellValue::Integer(3),
                CellValue::Null,
            ]
        );

        let desc = db
            .preview_table_filtered("t", 10, &PreviewFilter::None, Some(("v", SortDir::Desc)))
            .unwrap();
        let desc_vals: Vec<CellValue> = desc.rows.iter().map(|r| r[1].clone()).collect();
        assert_eq!(
            desc_vals,
            vec![
                CellValue::Integer(3),
                CellValue::Integer(2),
                CellValue::Integer(1),
                CellValue::Null,
            ]
        );
    }
}
