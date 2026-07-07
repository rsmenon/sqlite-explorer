use anyhow::Result;
use rusqlite::{Connection, OptionalExtension};

use crate::types::HistoryEntry;

const SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS saved_queries (
    id INTEGER PRIMARY KEY,
    title TEXT NOT NULL,
    sql TEXT NOT NULL,
    db_path TEXT NOT NULL,
    saved_at TEXT NOT NULL,
    last_run_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_saved_db ON saved_queries(db_path);
CREATE TABLE IF NOT EXISTS recent_dbs (
    path TEXT PRIMARY KEY,
    last_opened_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS history (
    id INTEGER PRIMARY KEY,
    query TEXT NOT NULL,
    db_path TEXT NOT NULL,
    ts TEXT NOT NULL,
    success INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_history_db ON history(db_path);
";

/// Cap on how many paths `recent_dbs` retains — oldest beyond this are dropped
/// on every upsert.
const RECENTS_CAP: usize = 15;

/// Cap on total `history` rows retained (across all databases) — oldest beyond
/// this are dropped on every insert. Only the most recent 200 per database are
/// ever loaded into the UI; this just keeps the store file bounded.
const HISTORY_CAP: usize = 1000;

#[derive(Debug, Clone)]
pub struct RecentDb {
    pub path: String,
    pub last_opened_at: String,
}

#[derive(Debug, Clone)]
pub struct SavedQuery {
    pub id: i64,
    pub title: String,
    pub sql: String,
    pub saved_at: String,
}

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open() -> Result<Self> {
        let dir = dirs::home_dir()
            .ok_or_else(|| anyhow::anyhow!("No home directory"))?
            .join(".sqex");
        std::fs::create_dir_all(&dir)?;
        let conn = Connection::open(dir.join("sqex.db"))?;
        Self::from_connection(conn)
    }

    /// Shared constructor: runs the (additive, `IF NOT EXISTS`) schema against
    /// any connection. Used by `open()` and, in tests, an in-memory connection.
    fn from_connection(conn: Connection) -> Result<Self> {
        conn.execute_batch(SCHEMA_SQL)?;
        Ok(Self { conn })
    }

    pub fn save_query(&self, title: &str, sql: &str, db_path: &str) -> Result<i64> {
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        self.conn.execute(
            "INSERT INTO saved_queries (title, sql, db_path, saved_at) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![title, sql, db_path, now],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn update_query(&self, id: i64, sql: &str) -> Result<()> {
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        self.conn.execute(
            "UPDATE saved_queries SET sql = ?1, saved_at = ?2 WHERE id = ?3",
            rusqlite::params![sql, now, id],
        )?;
        Ok(())
    }

    pub fn update_query_title(&self, id: i64, title: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE saved_queries SET title = ?1 WHERE id = ?2",
            rusqlite::params![title, id],
        )?;
        Ok(())
    }

    pub fn update_query_last_run(&self, id: i64) -> Result<()> {
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        self.conn.execute(
            "UPDATE saved_queries SET last_run_at = ?1 WHERE id = ?2",
            rusqlite::params![now, id],
        )?;
        Ok(())
    }

    pub fn delete_query(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM saved_queries WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn list_saved_queries(&self, db_path: &str) -> Result<Vec<SavedQuery>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, title, sql, saved_at \
             FROM saved_queries WHERE db_path = ?1 ORDER BY saved_at DESC",
        )?;
        let rows = stmt
            .query_map([db_path], |r| {
                Ok(SavedQuery {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    sql: r.get(2)?,
                    saved_at: r.get(3)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // ─── Recent databases ─────────────────────────────────────────────────────

    /// Record `path` as just-opened, bumping it to the front of the recents
    /// list. Prunes down to `RECENTS_CAP` entries (oldest first). Microsecond
    /// precision matters here (unlike the second-resolution timestamps used
    /// elsewhere in this store): re-opening an existing entry only updates its
    /// `last_opened_at`, not its `rowid`, so two events landing in the same
    /// second would otherwise tie-break on `rowid` and misorder a just-reopened
    /// entry behind a merely-older fresh insert.
    pub fn upsert_recent(&self, path: &str) -> Result<()> {
        let now = chrono::Local::now()
            .format("%Y-%m-%d %H:%M:%S%.6f")
            .to_string();
        self.conn.execute(
            "INSERT INTO recent_dbs (path, last_opened_at) VALUES (?1, ?2)
             ON CONFLICT(path) DO UPDATE SET last_opened_at = excluded.last_opened_at",
            rusqlite::params![path, now],
        )?;
        self.conn.execute(
            "DELETE FROM recent_dbs WHERE path NOT IN (
                SELECT path FROM recent_dbs
                ORDER BY last_opened_at DESC, rowid DESC
                LIMIT ?1
            )",
            [RECENTS_CAP as i64],
        )?;
        Ok(())
    }

    /// Remove `path` from the recents list (UX-F) — used by Settings' `d`
    /// key. Deleting a path that isn't present affects 0 rows, not an error.
    pub fn delete_recent(&self, path: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM recent_dbs WHERE path = ?1", [path])?;
        Ok(())
    }

    pub fn list_recent(&self, limit: usize) -> Result<Vec<RecentDb>> {
        let mut stmt = self.conn.prepare(
            "SELECT path, last_opened_at FROM recent_dbs \
             ORDER BY last_opened_at DESC, rowid DESC LIMIT ?1",
        )?;
        let rows = stmt
            .query_map([limit as i64], |r| {
                Ok(RecentDb {
                    path: r.get(0)?,
                    last_opened_at: r.get(1)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // ─── Query history (4b) ───────────────────────────────────────────────────

    /// Write-through from `run_query`: record one executed query. If the
    /// most recent row for this `db_path` has identical query text
    /// (consecutive repeat), its `ts`/`success` are updated in place instead
    /// of inserting a duplicate row (7b) — a different query interleaved in
    /// between still gets its own row. Prunes the table to `HISTORY_CAP` rows
    /// (oldest first, across all databases) only on the insert path.
    pub fn add_history(&self, query: &str, db_path: &str, success: bool) -> Result<()> {
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();

        let newest: Option<(i64, String)> = self
            .conn
            .query_row(
                "SELECT id, query FROM history WHERE db_path = ?1 ORDER BY id DESC LIMIT 1",
                [db_path],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;

        if let Some((id, newest_query)) = newest
            && newest_query == query
        {
            self.conn.execute(
                "UPDATE history SET ts = ?1, success = ?2 WHERE id = ?3",
                rusqlite::params![now, success, id],
            )?;
            return Ok(());
        }

        self.conn.execute(
            "INSERT INTO history (query, db_path, ts, success) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![query, db_path, now, success],
        )?;
        self.conn.execute(
            "DELETE FROM history WHERE id NOT IN (
                SELECT id FROM history ORDER BY id DESC LIMIT ?1
            )",
            [HISTORY_CAP as i64],
        )?;
        Ok(())
    }

    /// Most recent `limit` history entries for `db_path`, newest first —
    /// loaded into the in-memory history list when a database is opened.
    pub fn list_history(&self, db_path: &str, limit: usize) -> Result<Vec<HistoryEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT query, ts, success FROM history \
             WHERE db_path = ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(rusqlite::params![db_path, limit as i64], |r| {
                Ok(HistoryEntry {
                    query: r.get(0)?,
                    timestamp: r.get(1)?,
                    success: r.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // ─── Key/value settings ───────────────────────────────────────────────────

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let value = self
            .conn
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(value)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            rusqlite::params![key, value],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_store() -> Store {
        let conn = Connection::open_in_memory().expect("in-memory sqlite connection");
        Store::from_connection(conn).expect("schema init")
    }

    #[test]
    fn recent_dbs_round_trip_most_recent_first() {
        let store = test_store();
        store.upsert_recent("/tmp/a.db").unwrap();
        store.upsert_recent("/tmp/b.db").unwrap();
        store.upsert_recent("/tmp/c.db").unwrap();

        let recents = store.list_recent(15).unwrap();
        assert_eq!(
            recents.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
            vec!["/tmp/c.db", "/tmp/b.db", "/tmp/a.db"]
        );
    }

    #[test]
    fn recent_dbs_re_upsert_moves_to_front() {
        let store = test_store();
        store.upsert_recent("/tmp/a.db").unwrap();
        store.upsert_recent("/tmp/b.db").unwrap();
        store.upsert_recent("/tmp/a.db").unwrap(); // re-open a — should jump to front

        let recents = store.list_recent(15).unwrap();
        assert_eq!(recents[0].path, "/tmp/a.db");
        assert_eq!(recents.len(), 2); // no duplicate row for a.db
    }

    #[test]
    fn delete_recent_removes_only_the_given_path() {
        let store = test_store();
        store.upsert_recent("/tmp/a.db").unwrap();
        store.upsert_recent("/tmp/b.db").unwrap();

        store.delete_recent("/tmp/a.db").unwrap();

        let recents = store.list_recent(15).unwrap();
        assert_eq!(recents.len(), 1);
        assert_eq!(recents[0].path, "/tmp/b.db");
    }

    #[test]
    fn delete_recent_missing_path_is_not_an_error() {
        let store = test_store();
        store.upsert_recent("/tmp/a.db").unwrap();

        store.delete_recent("/tmp/does-not-exist.db").unwrap();

        assert_eq!(store.list_recent(15).unwrap().len(), 1);
    }

    #[test]
    fn recent_dbs_capped_at_15() {
        let store = test_store();
        for i in 0..20 {
            store.upsert_recent(&format!("/tmp/db{i}.db")).unwrap();
        }
        let recents = store.list_recent(100).unwrap();
        assert_eq!(recents.len(), 15);
        // The 5 oldest (db0..db4) should have been pruned; the most recent
        // (db19) should be first.
        assert_eq!(recents[0].path, "/tmp/db19.db");
        assert!(!recents.iter().any(|r| r.path == "/tmp/db0.db"));
    }

    #[test]
    fn history_round_trip_scoped_to_db_path_newest_first() {
        let store = test_store();
        store.add_history("SELECT 1", "/tmp/a.db", true).unwrap();
        store.add_history("SELECT 2", "/tmp/a.db", false).unwrap();
        store.add_history("SELECT 3", "/tmp/b.db", true).unwrap();

        let a = store.list_history("/tmp/a.db", 200).unwrap();
        assert_eq!(
            a.iter().map(|h| h.query.as_str()).collect::<Vec<_>>(),
            vec!["SELECT 2", "SELECT 1"]
        );
        assert!(!a[0].success);
        assert!(a[1].success);

        let b = store.list_history("/tmp/b.db", 200).unwrap();
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].query, "SELECT 3");
    }

    #[test]
    fn history_dedups_consecutive_identical_queries() {
        let store = test_store();
        store.add_history("SELECT 1", "/tmp/a.db", true).unwrap();
        store.add_history("SELECT 1", "/tmp/a.db", true).unwrap();
        store.add_history("SELECT 1", "/tmp/a.db", false).unwrap();

        let a = store.list_history("/tmp/a.db", 200).unwrap();
        assert_eq!(a.len(), 1, "3 identical consecutive runs collapse to 1 row");
        assert!(!a[0].success, "the row reflects the latest run's outcome");

        // A different query interleaved in between still gets its own row.
        store.add_history("SELECT 2", "/tmp/a.db", true).unwrap();
        store.add_history("SELECT 1", "/tmp/a.db", true).unwrap();
        let a = store.list_history("/tmp/a.db", 200).unwrap();
        assert_eq!(
            a.iter().map(|h| h.query.as_str()).collect::<Vec<_>>(),
            vec!["SELECT 1", "SELECT 2", "SELECT 1"]
        );
    }

    #[test]
    fn history_capped_globally() {
        let store = test_store();
        for i in 0..(HISTORY_CAP + 50) {
            store
                .add_history(&format!("SELECT {i}"), "/tmp/a.db", true)
                .unwrap();
        }
        let all = store.list_history("/tmp/a.db", HISTORY_CAP + 100).unwrap();
        assert_eq!(all.len(), HISTORY_CAP);
        // Newest survives, oldest pruned.
        assert_eq!(all[0].query, format!("SELECT {}", HISTORY_CAP + 49));
        assert!(!all.iter().any(|h| h.query == "SELECT 0"));
    }

    #[test]
    fn settings_round_trip_and_upsert() {
        let store = test_store();
        assert_eq!(store.get_setting("theme").unwrap(), None);

        store.set_setting("theme", "light").unwrap();
        assert_eq!(
            store.get_setting("theme").unwrap(),
            Some("light".to_string())
        );

        store.set_setting("theme", "dark").unwrap();
        assert_eq!(
            store.get_setting("theme").unwrap(),
            Some("dark".to_string())
        );
    }
}
