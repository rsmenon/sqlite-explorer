//! Shared, pure serialization helpers for clipboard copy (1b) and file export
//! (1c). Kept format-agnostic and side-effect-free (except the two `_to_file`
//! entry points) so the row/cell mapping logic is easy to test without a
//! database or a real clipboard.

use std::borrow::Cow;
use std::io::Write;

use crate::db::{Database, StreamEvent};
use crate::types::{CellValue, QueryResult};

// ─── Export format ──────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ExportFormat {
    Csv,
    Json,
}

impl ExportFormat {
    pub fn extension(&self) -> &'static str {
        match self {
            ExportFormat::Csv => "csv",
            ExportFormat::Json => "json",
        }
    }

    pub fn toggle(&self) -> Self {
        match self {
            ExportFormat::Csv => ExportFormat::Json,
            ExportFormat::Json => ExportFormat::Csv,
        }
    }
}

// ─── TSV (clipboard) ─────────────────────────────────────────────────────────

/// Render a single cell for TSV: NULL -> empty, everything else via `display()`.
fn tsv_field(value: &CellValue) -> Cow<'_, str> {
    if matches!(value, CellValue::Null) {
        Cow::Borrowed("")
    } else {
        value.display()
    }
}

/// Tab-join a row's cells for clipboard copy. No escaping — TSV has no
/// standard quoting; embedded tabs/newlines pass through as-is, matching
/// common spreadsheet-paste behavior.
pub fn row_to_tsv(row: &[CellValue]) -> String {
    row.iter()
        .map(|v| tsv_field(v).into_owned())
        .collect::<Vec<_>>()
        .join("\t")
}

/// TSV-encode a full in-memory result set: header line + one line per row.
pub fn result_to_tsv(result: &QueryResult) -> String {
    let mut out = result.columns.join("\t");
    out.push('\n');
    for row in &result.rows {
        out.push_str(&row_to_tsv(row));
        out.push('\n');
    }
    out
}

// ─── CSV ─────────────────────────────────────────────────────────────────────

/// Quote a single CSV field if it contains a comma, quote, or newline
/// (doubling embedded quotes). NULL -> empty field, never the text "NULL".
pub fn csv_field(value: &CellValue) -> String {
    if matches!(value, CellValue::Null) {
        return String::new();
    }
    csv_quote(&value.display())
}

fn csv_quote(s: &str) -> String {
    // '\r' must also force quoting (B8): an un-quoted bare `\r` is invisible
    // in most viewers but still a literal record terminator to strict CSV
    // parsers (and to Excel, which treats lone `\r` as a row break).
    if s.contains(',') || s.contains('"') || s.contains('\n') || s.contains('\r') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

pub fn csv_header(columns: &[String]) -> String {
    columns
        .iter()
        .map(|c| csv_quote(c))
        .collect::<Vec<_>>()
        .join(",")
}

pub fn csv_row_line(row: &[CellValue]) -> String {
    row.iter().map(csv_field).collect::<Vec<_>>().join(",")
}

// ─── JSON ────────────────────────────────────────────────────────────────────

/// Map a `CellValue` to a `serde_json::Value`: NULL -> null, numbers stay
/// numbers, blobs become a readable placeholder string (full blob export is
/// out of scope for this phase).
pub fn cell_to_json(value: &CellValue) -> serde_json::Value {
    match value {
        CellValue::Null => serde_json::Value::Null,
        CellValue::Integer(n) => serde_json::Value::from(*n),
        CellValue::Real(f) => serde_json::Number::from_f64(*f)
            .map(serde_json::Value::Number)
            .unwrap_or(serde_json::Value::Null),
        CellValue::Text(s) => serde_json::Value::String(s.clone()),
        CellValue::Blob { len, .. } => serde_json::Value::String(format!("<blob {len} B>")),
    }
}

/// Build one JSON object (column name -> value) for a row.
pub fn row_to_json_object(columns: &[String], row: &[CellValue]) -> serde_json::Value {
    let map: serde_json::Map<String, serde_json::Value> = columns
        .iter()
        .zip(row.iter())
        .map(|(c, v)| (c.clone(), cell_to_json(v)))
        .collect();
    serde_json::Value::Object(map)
}

// ─── File export ─────────────────────────────────────────────────────────────

/// Stream `query`'s results straight into the file at `path` (CSV or JSON),
/// never materializing the full result set — only one row's cells exist in
/// memory at a time. `query` must not be wrapped in LIMIT/OFFSET. Returns the
/// number of data rows written.
pub fn export_query_to_file(
    db: &Database,
    query: &str,
    format: ExportFormat,
    path: &str,
) -> anyhow::Result<usize> {
    let mut file = std::fs::File::create(path)?;
    match format {
        ExportFormat::Csv => db.stream_query(query, |event| {
            match event {
                StreamEvent::Header(cols) => writeln!(file, "{}", csv_header(cols))?,
                StreamEvent::Row(row) => writeln!(file, "{}", csv_row_line(row))?,
            }
            Ok(())
        }),
        ExportFormat::Json => {
            let mut columns: Vec<String> = vec![];
            let mut first = true;
            write!(file, "[")?;
            let count = db.stream_query(query, |event| {
                match event {
                    StreamEvent::Header(cols) => columns = cols.to_vec(),
                    StreamEvent::Row(row) => {
                        if first {
                            first = false;
                        } else {
                            write!(file, ",")?;
                        }
                        let obj = row_to_json_object(&columns, row);
                        write!(file, "{}", serde_json::to_string(&obj)?)?;
                    }
                }
                Ok(())
            })?;
            write!(file, "]")?;
            Ok(count)
        }
    }
}

/// Write an already-loaded `QueryResult` to `path` (CSV or JSON) without
/// re-running any SQL — used when the query that produced it isn't safely
/// re-runnable (not a plain `Statement::Query`, e.g. EXPLAIN output or a
/// parse-failure fallback result).
pub fn export_in_memory_to_file(
    result: &QueryResult,
    format: ExportFormat,
    path: &str,
) -> anyhow::Result<usize> {
    let mut file = std::fs::File::create(path)?;
    match format {
        ExportFormat::Csv => {
            writeln!(file, "{}", csv_header(&result.columns))?;
            for row in &result.rows {
                writeln!(file, "{}", csv_row_line(row))?;
            }
        }
        ExportFormat::Json => {
            write!(file, "[")?;
            for (i, row) in result.rows.iter().enumerate() {
                if i > 0 {
                    write!(file, ",")?;
                }
                let obj = row_to_json_object(&result.columns, row);
                write!(file, "{}", serde_json::to_string(&obj)?)?;
            }
            write!(file, "]")?;
        }
    }
    Ok(result.rows.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_row() -> Vec<CellValue> {
        vec![
            CellValue::Integer(1),
            CellValue::Text("Alice".to_string()),
            CellValue::Null,
            CellValue::Real(2.5),
            CellValue::Blob {
                len: 10,
                prefix: vec![0, 1, 2],
            },
        ]
    }

    #[test]
    fn tsv_row_joins_with_tabs_and_null_is_empty() {
        let row = sample_row();
        assert_eq!(row_to_tsv(&row), "1\tAlice\t\t2.5\t<blob 10 B>");
    }

    #[test]
    fn tsv_result_includes_header_and_trailing_newlines() {
        let result = QueryResult {
            columns: vec!["id".to_string(), "name".to_string()],
            rows: vec![
                vec![CellValue::Integer(1), CellValue::Text("a".to_string())],
                vec![CellValue::Integer(2), CellValue::Null],
            ],
        };
        assert_eq!(result_to_tsv(&result), "id\tname\n1\ta\n2\t\n");
    }

    #[test]
    fn csv_field_nulls_are_empty_and_plain_text_is_unquoted() {
        assert_eq!(csv_field(&CellValue::Null), "");
        assert_eq!(csv_field(&CellValue::Text("plain".to_string())), "plain");
        assert_eq!(csv_field(&CellValue::Integer(7)), "7");
    }

    #[test]
    fn csv_field_quotes_commas_quotes_and_newlines() {
        assert_eq!(
            csv_field(&CellValue::Text("has,comma".to_string())),
            "\"has,comma\""
        );
        assert_eq!(
            csv_field(&CellValue::Text("has\"quote".to_string())),
            "\"has\"\"quote\""
        );
        assert_eq!(
            csv_field(&CellValue::Text("has\nnewline".to_string())),
            "\"has\nnewline\""
        );
    }

    #[test]
    fn csv_field_quotes_carriage_returns() {
        // B8: a lone '\r' (no '\n') must still be quoted — it's a literal
        // record terminator to strict CSV parsers even though it renders
        // invisibly in most terminals/viewers.
        assert_eq!(
            csv_field(&CellValue::Text("has\rcr".to_string())),
            "\"has\rcr\""
        );
    }

    #[test]
    fn csv_row_line_joins_with_commas() {
        let row = sample_row();
        assert_eq!(csv_row_line(&row), "1,Alice,,2.5,<blob 10 B>");
    }

    #[test]
    fn csv_header_quotes_column_names_needing_it() {
        let columns = vec!["id".to_string(), "a,b".to_string()];
        assert_eq!(csv_header(&columns), "id,\"a,b\"");
    }

    #[test]
    fn json_value_mapping_covers_every_variant() {
        assert_eq!(cell_to_json(&CellValue::Null), serde_json::Value::Null);
        assert_eq!(
            cell_to_json(&CellValue::Integer(42)),
            serde_json::Value::from(42)
        );
        assert_eq!(
            cell_to_json(&CellValue::Real(1.5)),
            serde_json::Value::from(1.5)
        );
        assert_eq!(
            cell_to_json(&CellValue::Text("hi".to_string())),
            serde_json::Value::String("hi".to_string())
        );
        assert_eq!(
            cell_to_json(&CellValue::Blob {
                len: 5,
                prefix: vec![]
            }),
            serde_json::Value::String("<blob 5 B>".to_string())
        );
    }

    #[test]
    fn row_to_json_object_maps_columns_to_values() {
        let columns = vec!["id".to_string(), "name".to_string()];
        let row = vec![CellValue::Integer(1), CellValue::Null];
        let obj = row_to_json_object(&columns, &row);
        assert_eq!(obj, serde_json::json!({ "id": 1, "name": null }));
    }

    #[test]
    fn export_format_toggle_and_extension() {
        assert_eq!(ExportFormat::Csv.toggle(), ExportFormat::Json);
        assert_eq!(ExportFormat::Json.toggle(), ExportFormat::Csv);
        assert_eq!(ExportFormat::Csv.extension(), "csv");
        assert_eq!(ExportFormat::Json.extension(), "json");
    }
}
