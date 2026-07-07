use sqlparser::ast::{Insert, SqliteOnConflict, Statement};
use sqlparser::dialect::SQLiteDialect;
use sqlparser::parser::Parser;

pub fn parse_sql(sql: &str) -> Result<Vec<Statement>, String> {
    Parser::parse_sql(&SQLiteDialect {}, sql).map_err(|e| format!("Parse error: {e}"))
}

/// True for `Insert` statements that are actually a `REPLACE INTO` /
/// `INSERT OR REPLACE INTO` in disguise — sqlparser 0.55 represents both as
/// `Statement::Insert` with either `or == Some(SqliteOnConflict::Replace)` or
/// `replace_into == true` depending on the exact spelling. Checking both
/// fields is belt-and-braces across sqlparser versions/spellings. A plain
/// `INSERT INTO` has neither set and is not destructive.
fn is_replace_insert(insert: &Insert) -> bool {
    insert.or == Some(SqliteOnConflict::Replace) || insert.replace_into
}

pub fn is_destructive_stmt(stmt: &Statement) -> bool {
    match stmt {
        Statement::Delete { .. }
        | Statement::Drop { .. }
        | Statement::AlterTable { .. }
        | Statement::Update { .. }
        | Statement::Truncate { .. } => true,
        Statement::Insert(insert) => is_replace_insert(insert),
        _ => false,
    }
}

/// Heuristic destructive-statement check for SQL text that sqlparser failed to
/// parse (e.g. SQLite-specific syntax). Strips line (`--`) and block (`/* */`)
/// comments, then checks the first keyword against a destructive-statement
/// allowlist, case-insensitively. Used to gate the confirm dialog on the
/// parse-failure fallback path — never skip it just because sqlparser choked.
///
/// A leading `INSERT` is a special case (Fix 2): plain `INSERT INTO` is not
/// destructive, but `INSERT OR REPLACE INTO` is — checked as a two-word
/// prefix rather than added to the single-keyword allowlist above, so plain
/// `INSERT` stays excluded. Kept in agreement with `is_destructive_stmt`'s
/// `Insert`/`SqliteOnConflict::Replace` check — see `raw_and_stmt_classifiers_agree`.
pub fn is_destructive_raw(sql: &str) -> bool {
    let stripped = strip_comments(sql);
    let trimmed_upper = stripped.trim_start().to_uppercase();
    let first_word = trimmed_upper
        .split(|c: char| c.is_whitespace() || c == '(' || c == ';')
        .next()
        .unwrap_or("");
    if matches!(
        first_word,
        "DROP" | "DELETE" | "UPDATE" | "ALTER" | "TRUNCATE" | "REPLACE" | "VACUUM"
    ) {
        return true;
    }
    first_word == "INSERT" && trimmed_upper.starts_with("INSERT OR REPLACE")
}

/// The ~50 most common SQL keywords, offered as autocomplete candidates (4a)
/// alongside schema table/view names.
pub const SQL_KEYWORDS: &[&str] = &[
    "SELECT", "FROM", "WHERE", "INSERT", "UPDATE", "DELETE", "CREATE", "ALTER", "DROP", "JOIN",
    "LEFT", "RIGHT", "INNER", "OUTER", "ON", "AND", "OR", "NOT", "IN", "BETWEEN", "LIKE", "ORDER",
    "BY", "GROUP", "HAVING", "LIMIT", "OFFSET", "AS", "DISTINCT", "COUNT", "SUM", "AVG", "MIN",
    "MAX", "NULL", "IS", "EXISTS", "UNION", "ALL", "CASE", "WHEN", "THEN", "ELSE", "END", "VALUES",
    "INTO", "SET", "TABLE", "VIEW", "INDEX", "PRAGMA", "EXPLAIN",
];

/// Strip `--` line comments and `/* */` block comments from SQL text. Not a
/// full lexer — good enough for the leading-keyword heuristic above.
fn strip_comments(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut chars = sql.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '-' && chars.peek() == Some(&'-') {
            for c2 in chars.by_ref() {
                if c2 == '\n' {
                    break;
                }
            }
            out.push('\n');
        } else if c == '/' && chars.peek() == Some(&'*') {
            chars.next(); // consume '*'
            let mut prev = ' ';
            for c2 in chars.by_ref() {
                if prev == '*' && c2 == '/' {
                    break;
                }
                prev = c2;
            }
            out.push(' ');
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destructive_raw_matches_keywords_case_insensitively() {
        let cases: &[(&str, bool)] = &[
            ("DROP TABLE x", true),
            ("drop table x", true),
            ("DELETE FROM x", true),
            ("UPDATE x SET y = 1", true),
            ("ALTER TABLE x ADD COLUMN y", true),
            ("TRUNCATE TABLE x", true),
            ("REPLACE INTO x VALUES (1)", true),
            ("INSERT OR REPLACE INTO x VALUES (1)", true),
            ("insert or replace into x values (1)", true),
            ("VACUUM", true),
            ("vacuum;", true),
            ("SELECT * FROM x", false),
            ("INSERT INTO x VALUES (1)", false),
            ("CREATE TABLE x (a INT)", false),
            ("", false),
        ];
        for (sql, expected) in cases {
            assert_eq!(
                is_destructive_raw(sql),
                *expected,
                "is_destructive_raw({sql:?}) should be {expected}"
            );
        }
    }

    #[test]
    fn destructive_raw_strips_line_comments() {
        assert!(is_destructive_raw("-- a comment\nDELETE FROM x"));
        assert!(!is_destructive_raw(
            "-- DELETE FROM x is mentioned but not run"
        ));
    }

    #[test]
    fn destructive_raw_strips_block_comments() {
        assert!(is_destructive_raw("/* block */ UPDATE x SET y = 1"));
        assert!(is_destructive_raw("/* DROP TABLE y */ DROP TABLE x"));
    }

    #[test]
    fn destructive_raw_empty_comment_only_is_not_destructive() {
        assert!(!is_destructive_raw("-- just a comment"));
        assert!(!is_destructive_raw("/* just a comment */"));
    }

    #[test]
    fn destructive_stmt_covers_parsed_variants() {
        let destructive_sql: &[&str] = &[
            "DROP TABLE x",
            "DELETE FROM x",
            "UPDATE x SET y = 1",
            "ALTER TABLE x ADD COLUMN y INT",
            "TRUNCATE TABLE x",
        ];
        for sql in destructive_sql {
            let stmts = parse_sql(sql).unwrap_or_else(|e| panic!("failed to parse {sql:?}: {e}"));
            assert_eq!(stmts.len(), 1);
            assert!(
                is_destructive_stmt(&stmts[0]),
                "{sql:?} should be destructive"
            );
        }
    }

    #[test]
    fn destructive_stmt_excludes_selects_and_inserts() {
        let benign_sql: &[&str] = &["SELECT * FROM x", "INSERT INTO x VALUES (1)"];
        for sql in benign_sql {
            let stmts = parse_sql(sql).unwrap_or_else(|e| panic!("failed to parse {sql:?}: {e}"));
            assert_eq!(stmts.len(), 1);
            assert!(
                !is_destructive_stmt(&stmts[0]),
                "{sql:?} should not be destructive"
            );
        }
    }

    #[test]
    fn destructive_stmt_covers_replace_into_variants() {
        let destructive_sql: &[&str] = &[
            "REPLACE INTO x VALUES (1)",
            "INSERT OR REPLACE INTO x VALUES (1)",
        ];
        for sql in destructive_sql {
            let stmts = parse_sql(sql).unwrap_or_else(|e| panic!("failed to parse {sql:?}: {e}"));
            assert_eq!(stmts.len(), 1);
            assert!(
                is_destructive_stmt(&stmts[0]),
                "{sql:?} should be destructive"
            );
        }

        let stmts = parse_sql("INSERT INTO x VALUES (1)").unwrap();
        assert_eq!(stmts.len(), 1);
        assert!(
            !is_destructive_stmt(&stmts[0]),
            "plain INSERT INTO should not be destructive"
        );
    }

    /// Regression test for the bug fixed above: `is_destructive_raw` (used on
    /// the parse-failure fallback path) and `is_destructive_stmt` (used on
    /// the happy path) must agree on every statement both can classify —
    /// this is the test that would have caught `REPLACE INTO` being
    /// destructive on one path and not the other.
    #[test]
    fn raw_and_stmt_classifiers_agree() {
        let shared_sql: &[&str] = &[
            "DROP TABLE x",
            "DELETE FROM x",
            "UPDATE x SET y = 1",
            "REPLACE INTO x VALUES (1)",
            "INSERT OR REPLACE INTO x VALUES (1)",
            "SELECT 1",
            "INSERT INTO x VALUES (1)",
        ];
        for sql in shared_sql {
            let stmts = parse_sql(sql).unwrap_or_else(|e| panic!("failed to parse {sql:?}: {e}"));
            assert_eq!(stmts.len(), 1);
            assert_eq!(
                is_destructive_raw(sql),
                is_destructive_stmt(&stmts[0]),
                "is_destructive_raw and is_destructive_stmt disagree on {sql:?}"
            );
        }
    }
}
