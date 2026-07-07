// ─── Cell text sanitization (grid rendering only) ────────────────────────────

/// Replace control characters that would otherwise render oddly in a 1-row
/// grid cell: `\n` -> `⏎`, `\r` -> dropped, `\t` -> two spaces, any other C0
/// control character -> `·`. Borrows (no allocation) when `s` contains none of
/// these — the common case for ordinary text/number cells.
///
/// Used by the Results and Preview grid renderers, Row Detail's one-line
/// field display, and `compute_column_widths`' sampling (so the measured
/// width matches what's actually rendered). Value View intentionally does
/// NOT go through this — it shows the raw value, newlines and all.
pub fn sanitize_cell_text(s: &str) -> std::borrow::Cow<'_, str> {
    let needs_sanitizing = s
        .chars()
        .any(|c| c == '\n' || c == '\r' || c == '\t' || c.is_control());
    if !needs_sanitizing {
        return std::borrow::Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\n' => out.push('\u{23ce}'), // ⏎
            '\r' => {}                    // dropped
            '\t' => out.push_str("  "),
            c if c.is_control() => out.push('\u{00b7}'), // ·
            c => out.push(c),
        }
    }
    std::borrow::Cow::Owned(out)
}

#[derive(Debug, Clone)]
pub struct TableInfo {
    pub name: String,
    pub table_type: String, // "table" or "view"
}

/// What `PRAGMA table_xinfo`'s `hidden` column says about a column (index 6
/// of that pragma's result set) — `table_xinfo` is a superset of the older
/// `table_info` that also reports virtual-table hidden columns and
/// generated columns. Unknown integer values (future SQLite versions) map to
/// `Normal` rather than erroring, since it's the safe default (render it
/// like any other column).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnKind {
    Normal,
    /// Virtual-table hidden column (`hidden = 1`) — e.g. an FTS5 column not
    /// meant to be selected by `SELECT *`.
    Hidden,
    /// `GENERATED ALWAYS AS (...) VIRTUAL` (`hidden = 2`) — computed on read,
    /// not stored.
    GeneratedVirtual,
    /// `GENERATED ALWAYS AS (...) STORED` (`hidden = 3`) — computed on
    /// write and stored like a normal column.
    GeneratedStored,
}

impl ColumnKind {
    /// Map `table_xinfo`'s raw `hidden` integer (0-3) to a `ColumnKind`.
    pub fn from_hidden(n: i32) -> Self {
        match n {
            1 => ColumnKind::Hidden,
            2 => ColumnKind::GeneratedVirtual,
            3 => ColumnKind::GeneratedStored,
            _ => ColumnKind::Normal,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ColumnInfo {
    pub name: String,
    pub col_type: String,
    pub not_null: bool,
    pub default_value: Option<String>,
    pub primary_key: bool,
    /// From `table_xinfo`'s `hidden` column — normal, hidden, or generated
    /// (virtual/stored). See `ColumnKind`.
    pub kind: ColumnKind,
}

/// Maximum number of blob bytes retained in memory per cell. Blobs longer than
/// this are truncated; `Blob::len` still records the true, untruncated length.
pub const BLOB_PREFIX_CAP: usize = 4096; // 4 KiB

/// A single result-grid cell, typed so `NULL` is never confused with the text
/// `"NULL"` (B12). `display()` renders the same strings the old
/// `Vec<Vec<String>>` representation produced, so render call sites change
/// mechanically.
#[derive(Debug, Clone, PartialEq)]
pub enum CellValue {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    /// `len` is the blob's true byte length; `prefix` holds at most
    /// `BLOB_PREFIX_CAP` bytes of it (capped to keep large-blob previews cheap).
    Blob {
        len: usize,
        prefix: Vec<u8>,
    },
}

impl CellValue {
    /// Render this cell the way the UI has always displayed it: `NULL` for a
    /// null, plain text for text/numbers, `<blob N B>` for blobs.
    pub fn display(&self) -> std::borrow::Cow<'_, str> {
        match self {
            CellValue::Null => std::borrow::Cow::Borrowed("NULL"),
            CellValue::Integer(n) => std::borrow::Cow::Owned(n.to_string()),
            CellValue::Real(f) => std::borrow::Cow::Owned(format!("{f}")),
            CellValue::Text(s) => std::borrow::Cow::Borrowed(s.as_str()),
            CellValue::Blob { len, .. } => std::borrow::Cow::Owned(format!("<blob {len} B>")),
        }
    }
}

#[derive(Debug, Clone)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<CellValue>>,
}

// ─── Preview filter (2c, 2d) ──────────────────────────────────────────────────

/// The filter currently applied to Explore > Preview. `Contains` is the
/// free-text `f` filter (substring, OR-ed across all columns); `Eq` is the
/// exact-match filter preset by a `g` FK jump (2d) — kept as its own variant
/// (rather than reusing `Contains`) so the info strip can display *why* the
/// preview is filtered ("FK: to_col = value") instead of a generic message.
#[derive(Debug, Clone, PartialEq)]
pub enum PreviewFilter {
    None,
    Contains(String),
    Eq { column: String, value: String },
}

// ─── Sorting (2c) ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortDir {
    Asc,
    Desc,
}

impl SortDir {
    pub fn as_sql(&self) -> &'static str {
        match self {
            SortDir::Asc => "ASC",
            SortDir::Desc => "DESC",
        }
    }

    /// `▲`/`▼` indicator shown in a sorted column's header.
    pub fn arrow(&self) -> &'static str {
        match self {
            SortDir::Asc => "\u{25b2}",
            SortDir::Desc => "\u{25bc}",
        }
    }

    /// Cycle asc -> desc -> none (`None` return means "clear the sort").
    pub fn cycle(current: Option<SortDir>) -> Option<SortDir> {
        match current {
            None => Some(SortDir::Asc),
            Some(SortDir::Asc) => Some(SortDir::Desc),
            Some(SortDir::Desc) => None,
        }
    }
}

/// Type-aware comparison between two cells: numbers compare numerically
/// (mixing `Integer`/`Real` is fine), text compares lexicographically, and
/// anything else (Blob, or a Blob/Text mismatch) falls back to `display()`
/// lexicographic comparison. Does not handle NULL — see
/// `compare_cells_for_sort` for the NULL-aware, direction-aware wrapper used
/// by actual sort call sites.
pub fn compare_cell_values(a: &CellValue, b: &CellValue) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (CellValue::Integer(x), CellValue::Integer(y)) => x.cmp(y),
        (CellValue::Real(x), CellValue::Real(y)) => x.partial_cmp(y).unwrap_or(Ordering::Equal),
        (CellValue::Integer(x), CellValue::Real(y)) => {
            (*x as f64).partial_cmp(y).unwrap_or(Ordering::Equal)
        }
        (CellValue::Real(x), CellValue::Integer(y)) => {
            x.partial_cmp(&(*y as f64)).unwrap_or(Ordering::Equal)
        }
        (CellValue::Text(x), CellValue::Text(y)) => x.cmp(y),
        _ => a.display().cmp(&b.display()),
    }
}

/// NULL-aware, direction-aware cell comparator for client-side sort (2c):
/// NULLs always sort last, in either direction; everything else uses
/// `compare_cell_values`, reversed for `Desc`. `None` (a missing cell,
/// shouldn't normally happen but rows can be ragged) is treated like NULL.
pub fn compare_cells_for_sort(
    a: Option<&CellValue>,
    b: Option<&CellValue>,
    dir: SortDir,
) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(CellValue::Null), Some(CellValue::Null)) => Ordering::Equal,
        (Some(CellValue::Null), Some(_)) => Ordering::Greater,
        (Some(_), Some(CellValue::Null)) => Ordering::Less,
        (Some(av), Some(bv)) => {
            let base = compare_cell_values(av, bv);
            match dir {
                SortDir::Asc => base,
                SortDir::Desc => base.reverse(),
            }
        }
    }
}

/// Compute the filtered + sorted *view* into `rows` as a list of original
/// indices: a case-insensitive substring match across every cell when
/// `filter` is non-empty, then a stable sort by `sort` (column index,
/// direction) if given. Used for Query > Results' client-side, page-scoped
/// filter/sort (2c) — `rows` itself is never reordered or mutated, so
/// clearing the filter/sort restores the original order exactly.
pub fn filtered_sorted_row_indices(
    rows: &[Vec<CellValue>],
    filter: &str,
    sort: Option<(usize, SortDir)>,
) -> Vec<usize> {
    let needle = filter.trim().to_lowercase();
    let mut indices: Vec<usize> = (0..rows.len())
        .filter(|&i| {
            needle.is_empty()
                || rows[i]
                    .iter()
                    .any(|c| c.display().to_lowercase().contains(&needle))
        })
        .collect();
    if let Some((col, dir)) = sort {
        indices.sort_by(|&a, &b| compare_cells_for_sort(rows[a].get(col), rows[b].get(col), dir));
    }
    indices
}

// ─── Autocomplete (4a) ────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub enum CompletionKind {
    Table,
    View,
    Column,
    Keyword,
}

impl CompletionKind {
    /// Single-char glyph shown before the label in the completion popup.
    pub fn glyph(&self) -> char {
        match self {
            CompletionKind::Table => 'T',
            CompletionKind::View => 'V',
            CompletionKind::Column => 'C',
            CompletionKind::Keyword => 'K',
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompletionItem {
    pub label: String,
    pub kind: CompletionKind,
}

#[derive(Debug, Clone)]
pub struct HistoryEntry {
    pub query: String,
    pub timestamp: String,
    pub success: bool,
}

#[derive(Debug, Clone)]
pub struct PragmaInfo {
    pub name: String,
    pub value: String,
}

/// Page/payload/unused-byte stats from the `dbstat` virtual table (UX-G) —
/// split out of `TableStats` so its absence (the vtable isn't compiled into
/// every SQLite build) can be represented honestly as `None` rather than
/// faked as all-zero.
#[derive(Debug, Clone)]
pub struct StorageStats {
    /// B-tree pages allocated to this table (from dbstat)
    pub page_count: u64,
    /// Total payload bytes stored (from dbstat)
    pub payload_bytes: u64,
    /// Unused bytes in allocated pages (from dbstat)
    pub unused_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct TableStats {
    /// `None` when the `dbstat` query itself failed (UX-G, most commonly
    /// because the vtable isn't compiled into this SQLite build) — distinct
    /// from `Some` with all-zero fields, which means a genuinely empty
    /// table. Always `None` for views (no physical storage of their own).
    pub storage: Option<StorageStats>,
    /// Names of indexes on this table (from sqlite_master)
    pub index_names: Vec<String>,
    /// Row count recorded by the last ANALYZE run (from sqlite_stat1)
    pub analyzed_rows: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct VersionInfo {
    /// SQLite version of the bundled library (e.g., "3.45.0")
    pub library_version: String,
    /// SQLite version that last wrote to the DB file (e.g., "3.42.0")
    pub db_written_version: Option<String>,
    /// True if the DB was written by a newer SQLite than our bundled library
    pub newer_than_bundled: bool,
}

#[derive(Debug, Clone)]
pub struct IndexInfo {
    pub name: String,
    pub columns: Vec<String>,
    pub unique: bool,
    pub partial: bool,
    pub sql: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ForeignKey {
    pub from_column: String,
    pub to_table: String,
    pub to_column: String,
}

#[derive(Debug, Clone)]
pub struct ColumnStats {
    pub column: String,
    pub distinct_count: u64,
    pub null_count: u64,
    pub null_pct: f64,
    pub min_value: Option<String>,
    pub max_value: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_cell_text_borrows_clean_strings() {
        let s = "hello world 123";
        match sanitize_cell_text(s) {
            std::borrow::Cow::Borrowed(b) => assert_eq!(b, s),
            std::borrow::Cow::Owned(_) => panic!("clean string should not allocate"),
        }
    }

    #[test]
    fn sanitize_cell_text_replaces_newline() {
        assert_eq!(sanitize_cell_text("a\nb"), "a\u{23ce}b");
    }

    #[test]
    fn sanitize_cell_text_drops_carriage_return() {
        assert_eq!(sanitize_cell_text("a\rb"), "ab");
    }

    #[test]
    fn sanitize_cell_text_expands_tab_to_two_spaces() {
        assert_eq!(sanitize_cell_text("a\tb"), "a  b");
    }

    #[test]
    fn sanitize_cell_text_replaces_other_control_chars() {
        assert_eq!(sanitize_cell_text("a\u{0007}b"), "a\u{00b7}b"); // BEL
        assert_eq!(sanitize_cell_text("a\u{001b}b"), "a\u{00b7}b"); // ESC
    }

    #[test]
    fn sanitize_cell_text_mixed_controls() {
        assert_eq!(
            sanitize_cell_text("line1\r\nline2\tend\u{0007}"),
            "line1\u{23ce}line2  end\u{00b7}"
        );
    }

    #[test]
    fn display_reproduces_legacy_strings() {
        assert_eq!(CellValue::Null.display(), "NULL");
        assert_eq!(CellValue::Integer(42).display(), "42");
        assert_eq!(CellValue::Real(3.5).display(), "3.5");
        assert_eq!(CellValue::Text("hello".to_string()).display(), "hello");
        assert_eq!(
            CellValue::Blob {
                len: 12,
                prefix: vec![1, 2, 3]
            }
            .display(),
            "<blob 12 B>"
        );
    }

    #[test]
    fn null_is_not_the_text_null() {
        // The whole point of CellValue (B12): a real NULL and the literal text
        // 'NULL' render identically but must remain distinguishable by variant.
        let real_null = CellValue::Null;
        let literal_text = CellValue::Text("NULL".to_string());

        assert_eq!(real_null.display(), literal_text.display());
        assert_ne!(real_null, literal_text);
        assert!(matches!(real_null, CellValue::Null));
        assert!(!matches!(literal_text, CellValue::Null));
    }

    #[test]
    fn blob_display_uses_true_len_not_truncated_prefix_len() {
        // A blob larger than BLOB_PREFIX_CAP still reports its real length.
        let huge = CellValue::Blob {
            len: 1_000_000,
            prefix: vec![0u8; BLOB_PREFIX_CAP],
        };
        assert_eq!(huge.display(), "<blob 1000000 B>");
    }

    use std::cmp::Ordering;

    #[test]
    fn sort_dir_cycles_asc_desc_none() {
        assert_eq!(SortDir::cycle(None), Some(SortDir::Asc));
        assert_eq!(SortDir::cycle(Some(SortDir::Asc)), Some(SortDir::Desc));
        assert_eq!(SortDir::cycle(Some(SortDir::Desc)), None);
    }

    #[test]
    fn compare_cell_values_numeric_mixes_integer_and_real() {
        assert_eq!(
            compare_cell_values(&CellValue::Integer(1), &CellValue::Integer(2)),
            Ordering::Less
        );
        assert_eq!(
            compare_cell_values(&CellValue::Integer(3), &CellValue::Real(2.5)),
            Ordering::Greater
        );
        assert_eq!(
            compare_cell_values(&CellValue::Real(2.5), &CellValue::Integer(3)),
            Ordering::Less
        );
    }

    #[test]
    fn compare_cell_values_text_is_lexicographic_not_numeric() {
        // "10" < "9" lexicographically, unlike numeric comparison — proves
        // text doesn't get numeric treatment.
        assert_eq!(
            compare_cell_values(
                &CellValue::Text("10".to_string()),
                &CellValue::Text("9".to_string())
            ),
            Ordering::Less
        );
    }

    #[test]
    fn compare_cells_for_sort_nulls_always_last_both_directions() {
        let n = CellValue::Null;
        let v = CellValue::Integer(1);
        assert_eq!(
            compare_cells_for_sort(Some(&n), Some(&v), SortDir::Asc),
            Ordering::Greater
        );
        assert_eq!(
            compare_cells_for_sort(Some(&n), Some(&v), SortDir::Desc),
            Ordering::Greater
        );
        assert_eq!(
            compare_cells_for_sort(Some(&v), Some(&n), SortDir::Asc),
            Ordering::Less
        );
        assert_eq!(
            compare_cells_for_sort(Some(&v), Some(&n), SortDir::Desc),
            Ordering::Less
        );
        assert_eq!(
            compare_cells_for_sort(Some(&n), Some(&n), SortDir::Asc),
            Ordering::Equal
        );
    }

    #[test]
    fn compare_cells_for_sort_reverses_non_null_for_desc() {
        let a = CellValue::Integer(1);
        let b = CellValue::Integer(2);
        assert_eq!(
            compare_cells_for_sort(Some(&a), Some(&b), SortDir::Asc),
            Ordering::Less
        );
        assert_eq!(
            compare_cells_for_sort(Some(&a), Some(&b), SortDir::Desc),
            Ordering::Greater
        );
    }

    #[test]
    fn compare_cells_for_sort_treats_missing_cell_like_null() {
        let v = CellValue::Integer(1);
        assert_eq!(
            compare_cells_for_sort(None, Some(&v), SortDir::Asc),
            Ordering::Greater
        );
        assert_eq!(
            compare_cells_for_sort(None, None, SortDir::Asc),
            Ordering::Equal
        );
    }

    fn row(cells: Vec<CellValue>) -> Vec<CellValue> {
        cells
    }

    #[test]
    fn filtered_sorted_row_indices_no_filter_no_sort_is_identity() {
        let rows = vec![
            row(vec![CellValue::Integer(1)]),
            row(vec![CellValue::Integer(2)]),
            row(vec![CellValue::Integer(3)]),
        ];
        assert_eq!(filtered_sorted_row_indices(&rows, "", None), vec![0, 1, 2]);
    }

    #[test]
    fn filtered_sorted_row_indices_filters_case_insensitively_across_cells() {
        let rows = vec![
            row(vec![CellValue::Text("Alice".to_string())]),
            row(vec![CellValue::Text("Bob".to_string())]),
            row(vec![CellValue::Text("alicia".to_string())]),
        ];
        assert_eq!(filtered_sorted_row_indices(&rows, "ALI", None), vec![0, 2]);
    }

    #[test]
    fn filtered_sorted_row_indices_sorts_by_column_asc_and_desc() {
        let rows = vec![
            row(vec![CellValue::Integer(3)]),
            row(vec![CellValue::Integer(1)]),
            row(vec![CellValue::Integer(2)]),
        ];
        assert_eq!(
            filtered_sorted_row_indices(&rows, "", Some((0, SortDir::Asc))),
            vec![1, 2, 0]
        );
        assert_eq!(
            filtered_sorted_row_indices(&rows, "", Some((0, SortDir::Desc))),
            vec![0, 2, 1]
        );
    }

    #[test]
    fn filtered_sorted_row_indices_combines_filter_and_sort() {
        let rows = vec![
            row(vec![
                CellValue::Text("zzz".to_string()),
                CellValue::Integer(5),
            ]),
            row(vec![
                CellValue::Text("keep-b".to_string()),
                CellValue::Integer(2),
            ]),
            row(vec![
                CellValue::Text("keep-a".to_string()),
                CellValue::Integer(1),
            ]),
        ];
        // Filter to rows containing "keep", then sort by column 1 ascending.
        assert_eq!(
            filtered_sorted_row_indices(&rows, "keep", Some((1, SortDir::Asc))),
            vec![2, 1]
        );
    }

    #[test]
    fn filtered_sorted_row_indices_sort_is_stable_on_ties() {
        let rows = vec![
            row(vec![CellValue::Integer(1)]),
            row(vec![CellValue::Integer(1)]),
            row(vec![CellValue::Integer(1)]),
        ];
        // All equal — original relative order must be preserved.
        assert_eq!(
            filtered_sorted_row_indices(&rows, "", Some((0, SortDir::Asc))),
            vec![0, 1, 2]
        );
    }
}
