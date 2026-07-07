pub mod explore;
pub mod popups;
pub mod query;
pub mod settings;

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Paragraph},
};

use crate::app::{App, Focus, Tab};
use crate::theme;
use crate::types::{CellValue, sanitize_cell_text};

// ─── Shared helpers ───────────────────────────────────────────────────────────

pub(crate) fn active_block(title: &str, focused: bool) -> Block<'_> {
    Block::bordered()
        .border_type(BorderType::Plain)
        .title(format!(" {title} "))
        .title_style(if focused {
            // Bold focused titles (8) — a focus cue visible even in
            // screenshots/terminals that don't render the border color
            // distinction clearly.
            Style::default()
                .fg(theme::accent_dim())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::accent_dim())
        })
        .border_style(if focused {
            Style::default().fg(theme::border_focus())
        } else {
            Style::default().fg(theme::border())
        })
}

pub(crate) fn highlight_style() -> Style {
    Style::default()
        .bg(theme::highlight_bg())
        .fg(theme::fg_bright())
        .add_modifier(Modifier::BOLD)
}

/// Computes visible columns and their widths by sampling data to determine natural widths.
///
/// Returns `(visible_cols, constraints)` where `visible_cols` is a list of
/// `(column_index, column_name)` pairs that fit in `available_width`, and `constraints`
/// is the corresponding `Constraint` for each column.
pub(crate) fn compute_column_widths(
    available_width: u16,
    columns: &[String],
    rows: &[Vec<CellValue>],
    x_offset: usize,
    max_sample_rows: usize,
) -> (Vec<(usize, String)>, Vec<Constraint>) {
    if columns.is_empty() {
        return (vec![], vec![]);
    }

    // Usable width after subtracting borders (2) and per-column spacing (1 each).
    // We compute the number of columns that fit iteratively below.
    let usable = available_width.saturating_sub(2) as usize;

    let start = x_offset.min(columns.len().saturating_sub(1));

    // Compute natural width for every column from `start` onward.
    let natural_widths: Vec<(usize, String, usize)> = columns
        .iter()
        .enumerate()
        .skip(start)
        .map(|(i, name)| {
            let header_len = name.chars().count();
            let max_data_len = rows
                .iter()
                .take(max_sample_rows)
                .map(|row| {
                    row.get(i)
                        .map(|v| sanitize_cell_text(&v.display()).chars().count())
                        .unwrap_or(0)
                })
                .max()
                .unwrap_or(0);
            let natural = header_len.max(max_data_len).clamp(4, 40);
            (i, name.clone(), natural)
        })
        .collect();

    // Determine how many columns fit: each column occupies its natural width plus
    // 1 for column spacing (the last column has no trailing space, but Table adds
    // column_spacing between columns so budget conservatively as +1 each).
    let mut taken = 0usize;
    let mut visible: Vec<(usize, String, usize)> = vec![];
    for entry in &natural_widths {
        let needed = entry.2 + if visible.is_empty() { 0 } else { 1 };
        if taken + needed > usable && !visible.is_empty() {
            break;
        }
        taken += needed;
        visible.push(entry.clone());
    }

    if visible.is_empty() {
        // Fallback: always show at least one column, truncated.
        if let Some(first) = natural_widths.into_iter().next() {
            let w = usable.max(4) as u16;
            return (vec![(first.0, first.1)], vec![Constraint::Length(w)]);
        }
        return (vec![], vec![]);
    }

    let total_natural: usize = visible.iter().map(|e| e.2).sum();

    let constraints: Vec<Constraint> = if total_natural <= usable {
        // All columns fit at natural width.
        visible
            .iter()
            .map(|e| Constraint::Length(e.2 as u16))
            .collect()
    } else {
        // Scale proportionally so they fill the usable area.
        visible
            .iter()
            .map(|e| {
                let scaled = (e.2 * usable / total_natural).max(4);
                Constraint::Length(scaled as u16)
            })
            .collect()
    };

    let cols = visible.into_iter().map(|(i, name, _)| (i, name)).collect();
    (cols, constraints)
}

/// Cache key + value shape shared by `QueryState::results_width_cache` and
/// `ExploreState::preview_width_cache` (6b).
pub(crate) type ColumnWidthCache =
    Option<((u64, u16, usize), (Vec<(usize, String)>, Vec<Constraint>))>;

/// Memoized wrapper around `compute_column_widths` (6b): `compute_column_widths`
/// samples every visible cell's `display()` + `sanitize_cell_text()` output on
/// every call, which is wasted work on every single frame if nothing about the
/// grid actually changed since the last one. `gen` (bumped whenever the
/// underlying result set/preview is replaced — see `results_gen`/`preview_gen`)
/// plus `grid_width`/`x_offset` (the only other inputs that affect the output)
/// form the cache key; a hit clones the small `(Vec<(usize,String)>,
/// Vec<Constraint>)` pair instead of recomputing it. `cache` lives on `App`
/// (not a local render variable) so it survives across frames — the same
/// documented-exception category as the pan-follow mutation of `results_x`/
/// `preview_x` (CLAUDE.md's architecture paragraph).
#[allow(clippy::too_many_arguments)]
pub(crate) fn cached_column_widths(
    cache: &mut ColumnWidthCache,
    generation: u64,
    grid_width: u16,
    x_offset: usize,
    columns: &[String],
    rows: &[Vec<CellValue>],
    max_sample_rows: usize,
) -> (Vec<(usize, String)>, Vec<Constraint>) {
    let key = (generation, grid_width, x_offset);
    if let Some((cached_key, cached_val)) = cache.as_ref()
        && *cached_key == key
    {
        return cached_val.clone();
    }
    let result = compute_column_widths(grid_width, columns, rows, x_offset, max_sample_rows);
    *cache = Some((key, result.clone()));
    result
}

/// Returns just the filename component of a path string (after the last
/// `/`). Shared by the Explore info strip and the Settings recents list.
pub(crate) fn db_filename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

pub(crate) fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

// ─── Hint bar helper ──────────────────────────────────────────────────────────

/// Renders a 1-line hint bar. `hints` is a slice of (key, description) pairs.
/// Only renders when `focused` is true; leaves the area blank otherwise.
pub(crate) fn render_hint_bar(
    frame: &mut Frame,
    area: Rect,
    hints: &[(&str, &str)],
    focused: bool,
) {
    if !focused {
        return;
    }
    let spans: Vec<Span> = hints
        .iter()
        .flat_map(|(key, desc)| {
            vec![
                Span::styled(format!(" {key}"), Style::default().fg(theme::accent_dim())),
                Span::styled(format!(": {desc}  "), Style::default().fg(theme::fg_dim())),
            ]
        })
        .collect();
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

// ─── Root render ──────────────────────────────────────────────────────────────

pub fn render(app: &mut App, frame: &mut Frame) {
    let area = frame.area();

    // 6d: Small terminal guard
    if area.width < 80 || area.height < 24 {
        let msg = format!(
            "Terminal too small ({}x{}). Minimum: 80x24.",
            area.width, area.height
        );
        frame.render_widget(
            Paragraph::new(msg)
                .style(Style::default().fg(theme::warn()))
                .alignment(ratatui::layout::Alignment::Center),
            area,
        );
        return;
    }

    // Outer layout: tab bar (bordered) | body | global status footer
    let outer = Layout::vertical([
        Constraint::Length(3), // tab bar pane
        Constraint::Fill(1),   // body
        Constraint::Length(1), // global status footer (2)
    ])
    .split(area);

    render_tabs(app, frame, outer[0]);

    match app.tab {
        Tab::Explore => explore::render_explore(app, frame, outer[1]),
        Tab::Query => query::render_query(app, frame, outer[1]),
        Tab::Settings => settings::render_settings(app, frame, outer[1]),
    }

    render_status_footer(app, frame, outer[2]);

    // Confirm dialog — rendered on top
    if let Some(ref dialog) = app.confirm_dialog {
        popups::render_confirm_dialog(frame, area, dialog);
    }

    // Export dialog — wins over everything except the help overlay
    if app.export_dialog.visible {
        popups::render_export_dialog(frame, area, &app.export_dialog);
    }

    // Overlay popups on top
    match app.tab {
        Tab::Explore => {
            if let Some(row_idx) = app.explore.row_detail
                && let Some(ref res) = app.explore.preview
                && let Some(row) = res.rows.get(row_idx)
            {
                popups::render_row_detail(
                    frame,
                    area,
                    &res.columns,
                    row,
                    app.explore.row_detail_field,
                );
            }
        }
        Tab::Query => {
            if let Some(row_idx) = app.query.row_detail
                && let Some(Ok(ref res)) = app.query.results
                && let Some(row) = res.rows.get(row_idx)
            {
                popups::render_row_detail(
                    frame,
                    area,
                    &res.columns,
                    row,
                    app.query.row_detail_field,
                );
            }
        }
        _ => {}
    }

    // Value View — sits on top of Row Detail (or the grid, if opened
    // directly), but still under Help.
    if app.value_view.visible {
        popups::render_value_view(frame, area, &app.value_view);
    }

    // Help overlay sits on top of Row Detail/Value View...
    if app.help_visible {
        popups::render_help_overlay(frame, area, app.help_scroll);
    }

    // Quit dialog — rendered absolute last so it sits on top of *everything*,
    // including Help: `handle_event` checks `quit_dialog` before every other
    // dialog/popup (including Help and Ctrl+C's own supersede logic), so once
    // it's open it owns the keyboard regardless of what else is still marked
    // visible underneath — the render order must match that priority.
    if app.quit_dialog {
        popups::render_quit_dialog(frame, area, app.quit_dialog_yes);
    }
}

/// Global, app-wide transient status line (2) — shown dim/muted for ~4
/// seconds from when it was set (`App::set_status`), regardless of the
/// active tab. Blank once expired; no timer machinery, just an elapsed-time
/// check at render. `pub(crate)` so `main.rs`'s dirty-flag event loop (6a)
/// can compute how long to poll for before the footer needs to clear itself.
pub(crate) const STATUS_MESSAGE_TTL: std::time::Duration = std::time::Duration::from_secs(4);

fn render_status_footer(app: &App, frame: &mut Frame, area: Rect) {
    if let Some((msg, at)) = &app.status_message
        && at.elapsed() < STATUS_MESSAGE_TTL
    {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!(" {msg}"),
                Style::default().fg(theme::fg_muted()),
            ))),
            area,
        );
    }
}

// ─── Tab bar ──────────────────────────────────────────────────────────────────

fn render_tabs(app: &App, frame: &mut Frame, area: Rect) {
    let topbar_focused = app.focus == Focus::TopBar;
    let tab_idx = match app.tab {
        Tab::Explore => 0,
        Tab::Query => 1,
        Tab::Settings => 2,
    };

    // Bordered pane, no title
    let block = Block::bordered()
        .border_type(BorderType::Plain)
        .border_style(if topbar_focused {
            Style::default().fg(theme::border_focus())
        } else {
            Style::default().fg(theme::border())
        });
    let inner = block.inner(area);
    frame.render_widget(block, area);

    // Logo column: " ◈ SQEX ◈ │" — 11 display columns
    let logo_width: u16 = 11;

    let cols =
        Layout::horizontal([Constraint::Length(logo_width), Constraint::Fill(1)]).split(inner);

    // ── Logo ──────────────────────────────────────────────────────────────────
    let logo_line = Line::from(vec![
        Span::raw(" "),
        Span::styled(
            "\u{25c8}",
            Style::default()
                .fg(theme::fg_bright())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            " SQEX ",
            Style::default()
                .fg(theme::accent_dim())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            "\u{25c8}",
            Style::default()
                .fg(theme::fg_bright())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" \u{2502}", Style::default().fg(theme::fg_muted())),
    ]);
    frame.render_widget(Paragraph::new(logo_line), cols[0]);

    // ── Tab labels ────────────────────────────────────────────────────────────
    // Each entry: (shortcut key, rest of label)
    let tabs: &[(&str, &str)] = &[("E", "xplore"), ("Q", "uery"), ("I", "nfo")];

    let mut spans: Vec<Span> = vec![Span::raw(" ")];
    for (i, (key, rest)) in tabs.iter().enumerate() {
        let active = i == tab_idx;
        let active_style = Style::default()
            .bg(theme::tab_active_bg())
            .fg(theme::tab_active_fg())
            .add_modifier(Modifier::BOLD);
        let dim_style = Style::default().fg(theme::fg_dim());

        if topbar_focused {
            // Show shortcut key highlighted in accent
            let key_style = if active {
                Style::default()
                    .bg(theme::tab_active_bg())
                    .fg(theme::accent_dim())
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme::accent_dim())
            };
            let wrap_style = if active { active_style } else { dim_style };
            spans.push(Span::styled("  [", wrap_style));
            spans.push(Span::styled(*key, key_style));
            spans.push(Span::styled(format!("]{}  ", rest), wrap_style));
        } else {
            let style = if active { active_style } else { dim_style };
            spans.push(Span::styled(format!("  {}{}  ", key, rest), style));
        }
    }

    // First-run hint (5c): shown until Help is opened once, then never again.
    if app.show_help_hint {
        spans.push(Span::styled(
            "  press ? for help",
            Style::default().fg(theme::fg_muted()),
        ));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), cols[1]);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_row(vals: &[&str]) -> Vec<CellValue> {
        vals.iter()
            .map(|v| CellValue::Text(v.to_string()))
            .collect()
    }

    fn lengths(constraints: &[Constraint]) -> Vec<u16> {
        constraints
            .iter()
            .map(|c| match c {
                Constraint::Length(n) => *n,
                other => panic!("expected Length, got {other:?}"),
            })
            .collect()
    }

    #[test]
    fn empty_columns_yield_nothing() {
        let (cols, widths) = compute_column_widths(80, &[], &[], 0, 100);
        assert!(cols.is_empty());
        assert!(widths.is_empty());
    }

    #[test]
    fn empty_rows_size_from_headers_with_min_width() {
        let columns = vec!["id".to_string(), "a_much_longer_header".to_string()];
        let (cols, widths) = compute_column_widths(80, &columns, &[], 0, 100);
        assert_eq!(cols.len(), 2);
        let w = lengths(&widths);
        assert_eq!(w[0], 4); // "id" clamped up to the 4-char minimum
        assert_eq!(w[1], 20); // header length
    }

    #[test]
    fn data_wider_than_header_wins_up_to_the_40_char_cap() {
        let columns = vec!["v".to_string()];
        let rows = vec![text_row(&[&"x".repeat(100)])];
        let (_, widths) = compute_column_widths(200, &columns, &rows, 0, 100);
        assert_eq!(lengths(&widths), vec![40]); // capped
    }

    #[test]
    fn narrow_terminal_falls_back_to_one_truncated_column() {
        let columns = vec!["wide_column_one".to_string(), "wide_column_two".to_string()];
        let rows = vec![text_row(&[&"x".repeat(40), &"y".repeat(40)])];
        // Too narrow for even the first column's natural width.
        let (cols, widths) = compute_column_widths(10, &columns, &rows, 0, 100);
        assert_eq!(cols.len(), 1);
        assert_eq!(cols[0].0, 0);
        assert_eq!(lengths(&widths), vec![8]); // usable = 10 - 2 borders
    }

    #[test]
    fn x_offset_skips_leading_columns() {
        let columns = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let (cols, _) = compute_column_widths(80, &columns, &[], 1, 100);
        assert_eq!(cols.first().map(|(i, _)| *i), Some(1));
        assert!(!cols.iter().any(|(i, _)| *i == 0));
    }

    #[test]
    fn x_offset_past_the_end_clamps_to_last_column() {
        let columns = vec!["a".to_string(), "b".to_string()];
        let (cols, _) = compute_column_widths(80, &columns, &[], 99, 100);
        assert_eq!(cols.len(), 1);
        assert_eq!(cols[0].0, 1);
    }

    #[test]
    fn widths_never_exceed_usable_area() {
        // 5 columns of natural width ~20 in an 80-wide area: only some fit,
        // and whatever is visible must fit within usable (78) including
        // 1-char spacing between columns.
        let columns: Vec<String> = (0..5).map(|i| format!("col{i}")).collect();
        let rows = vec![text_row(&[
            &"x".repeat(20),
            &"x".repeat(20),
            &"x".repeat(20),
            &"x".repeat(20),
            &"x".repeat(20),
        ])];
        let (cols, widths) = compute_column_widths(80, &columns, &rows, 0, 100);
        assert!(!cols.is_empty());
        let total: u16 = lengths(&widths).iter().sum::<u16>() + (cols.len() as u16 - 1);
        assert!(total <= 78, "total {total} exceeds usable 78");
    }

    #[test]
    fn format_size_units() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(2048), "2.0 KB");
        assert_eq!(format_size(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(format_size(3 * 1024 * 1024 * 1024), "3.0 GB");
    }
}
