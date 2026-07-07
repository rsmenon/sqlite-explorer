use ratatui::text::Text;
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Flex, Layout, Margin, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, Padding, Paragraph, Wrap},
};

use crate::app::{ConfirmDialog, ExportDialog, ValueView};
use crate::export::ExportFormat;
use crate::theme;
use crate::types::CellValue;

pub fn render_confirm_dialog(frame: &mut Frame, area: Rect, dialog: &ConfirmDialog) {
    let content_lines = 3 + dialog.destructive_lines.len() as u16 + 3; // title + gap + stmts + gap + buttons + hint
    let h = content_lines.min(area.height.saturating_sub(4)).max(7);
    let w = 50u16.min(area.width.saturating_sub(4)).max(30);

    let [vert] = Layout::vertical([Constraint::Length(h)])
        .flex(Flex::Center)
        .areas(area);
    let [dialog_area] = Layout::horizontal([Constraint::Length(w)])
        .flex(Flex::Center)
        .areas(vert);

    frame.render_widget(Clear, dialog_area);

    let block = Block::bordered()
        .border_type(BorderType::Plain)
        .border_style(Style::default().fg(theme::warn()))
        .style(Style::default().bg(theme::dialog_bg()).fg(theme::fg()))
        .title(" Confirm ")
        .title_style(Style::default().fg(theme::warn()))
        .title_alignment(Alignment::Center);

    let inner = block.inner(dialog_area);
    frame.render_widget(block, dialog_area);

    let btn = |label: &'static str, active: bool| -> Span<'static> {
        if active {
            Span::styled(
                label,
                Style::default()
                    .fg(theme::fg_bright())
                    .bg(theme::accent_dim())
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            Span::styled(
                label,
                Style::default().fg(theme::fg()).bg(theme::bg_elevated()),
            )
        }
    };

    let mut lines = vec![
        Line::from(Span::styled(
            &dialog.message,
            Style::default()
                .fg(theme::warn())
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
    ];

    for (i, stmt) in dialog.destructive_lines.iter().enumerate() {
        lines.push(Line::from(vec![
            Span::styled(
                format!("  [{}] ", i + 1),
                Style::default().fg(theme::fg_dim()),
            ),
            Span::styled(stmt.clone(), Style::default().fg(theme::err())),
        ]));
    }

    lines.push(Line::from(""));
    lines.push(Line::from(vec![
        Span::raw("      "),
        btn(" Yes ", dialog.yes_selected),
        Span::raw("  "),
        btn(" No ", !dialog.yes_selected),
    ]));
    lines.push(Line::from(Span::styled(
        "y/n to choose  ·  Enter to confirm",
        Style::default().fg(theme::fg_muted()),
    )));

    frame.render_widget(
        Paragraph::new(lines)
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: false }),
        inner,
    );
}

pub fn render_export_dialog(frame: &mut Frame, area: Rect, dialog: &ExportDialog) {
    const W: u16 = 52;
    const H: u16 = 9;
    // One extra line for the overwrite warning (9) when it applies.
    let h_wanted = if dialog.confirm_overwrite { H + 1 } else { H };
    let w = W.min(area.width.saturating_sub(4));
    let h = h_wanted.min(area.height.saturating_sub(4));

    let [vert] = Layout::vertical([Constraint::Length(h)])
        .flex(Flex::Center)
        .areas(area);
    let [dialog_area] = Layout::horizontal([Constraint::Length(w)])
        .flex(Flex::Center)
        .areas(vert);

    frame.render_widget(Clear, dialog_area);

    let block = Block::bordered()
        .border_type(BorderType::Plain)
        .border_style(Style::default().fg(theme::dialog_border()))
        .style(Style::default().bg(theme::dialog_bg()).fg(theme::fg()))
        .title(" Export ")
        .title_style(Style::default().fg(theme::accent_dim()))
        .title_alignment(Alignment::Center);
    let inner = block.inner(dialog_area);
    frame.render_widget(block, dialog_area);

    let fmt_btn = |label: &'static str, active: bool| -> Span<'static> {
        if active {
            Span::styled(
                label,
                Style::default()
                    .fg(theme::fg_bright())
                    .bg(theme::accent_dim())
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            Span::styled(
                label,
                Style::default().fg(theme::fg()).bg(theme::bg_elevated()),
            )
        }
    };

    // Filename line with a visible block cursor at `dialog.cursor`.
    let chars: Vec<char> = dialog.filename.chars().collect();
    let cursor = dialog.cursor.min(chars.len());
    let before: String = chars[..cursor].iter().collect();
    let at: String = if cursor < chars.len() {
        chars[cursor].to_string()
    } else {
        " ".to_string()
    };
    let after: String = if cursor < chars.len() {
        chars[cursor + 1..].iter().collect()
    } else {
        String::new()
    };

    let mut lines = vec![
        Line::from(""),
        Line::from(vec![
            Span::styled("  Format:  ", Style::default().fg(theme::fg_dim())),
            fmt_btn(" CSV ", dialog.format == ExportFormat::Csv),
            Span::raw("  "),
            fmt_btn(" JSON ", dialog.format == ExportFormat::Json),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "  Filename:",
            Style::default().fg(theme::fg_dim()),
        )),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(before, Style::default().fg(theme::fg())),
            // Reverse video (5): reads as a solid cursor block in both
            // light and dark terminals without a dedicated ANSI color.
            Span::styled(at, Style::default().add_modifier(Modifier::REVERSED)),
            Span::styled(after, Style::default().fg(theme::fg())),
        ]),
    ];

    // Overwrite confirm (9): the first `Enter` on an existing filename stops
    // short of writing and shows this warning; a second `Enter` proceeds.
    if dialog.confirm_overwrite {
        lines.push(Line::from(Span::styled(
            "  file exists \u{2014} Enter again to overwrite",
            Style::default().fg(theme::warn()),
        )));
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "  Tab: format  \u{b7}  Enter: write  \u{b7}  Esc: cancel",
        Style::default().fg(theme::fg_muted()),
    )));

    frame.render_widget(Paragraph::new(lines), inner);
}

pub fn render_quit_dialog(frame: &mut Frame, area: Rect, yes_selected: bool) {
    const W: u16 = 46;
    // 4 content lines + 2 border rows — H=5 used to clip the hint line off.
    const H: u16 = 6;

    // Center the dialog
    let [vert] = Layout::vertical([Constraint::Length(H)])
        .flex(Flex::Center)
        .areas(area);
    let [dialog_area] = Layout::horizontal([Constraint::Length(W)])
        .flex(Flex::Center)
        .areas(vert);

    frame.render_widget(Clear, dialog_area);

    let block = Block::bordered()
        .border_type(BorderType::Plain)
        .border_style(Style::default().fg(theme::dialog_border()))
        .style(Style::default().bg(theme::dialog_bg()).fg(theme::fg()))
        .title(" Quit ")
        .title_style(Style::default().fg(theme::accent_dim()))
        .title_alignment(Alignment::Center);

    let inner = block.inner(dialog_area);
    frame.render_widget(block, dialog_area);

    let btn = |label: &'static str, active: bool| -> Span<'static> {
        if active {
            Span::styled(
                label,
                Style::default()
                    .fg(theme::fg_bright())
                    .bg(theme::accent_dim())
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            Span::styled(
                label,
                Style::default().fg(theme::fg()).bg(theme::bg_elevated()),
            )
        }
    };

    let lines = vec![
        Line::from(""),
        Line::from(vec![
            Span::styled("Quit sqex?  ", Style::default().fg(theme::fg_dim())),
            btn(" Yes ", yes_selected),
            Span::raw("  "),
            btn(" No ", !yes_selected),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "y/n to choose  ·  Enter to confirm",
            Style::default().fg(theme::fg_muted()),
        )),
    ];

    frame.render_widget(Paragraph::new(lines).alignment(Alignment::Center), inner);
}

pub fn render_row_detail(
    frame: &mut Frame,
    area: Rect,
    columns: &[String],
    row: &[CellValue],
    selected_field: usize,
) {
    let popup_w = (area.width * 70 / 100)
        .max(40)
        .min(area.width.saturating_sub(4));
    let popup_h = (columns.len() as u16 + 4)
        .min(area.height.saturating_sub(4))
        .max(6);
    let popup_h = popup_h.min(30);

    let x = (area.width - popup_w) / 2;
    let y = (area.height - popup_h) / 2;
    let popup_area = Rect::new(area.x + x, area.y + y, popup_w, popup_h);

    frame.render_widget(Clear, popup_area);

    let block = Block::bordered()
        .border_type(BorderType::Double)
        .border_style(Style::default().fg(theme::dialog_border()))
        .title(" Row Detail  [j/k: field \u{b7} Enter/v: value \u{b7} y: copy \u{b7} Esc: close] ")
        .title_alignment(Alignment::Center);

    let inner = block.inner(popup_area);
    frame.render_widget(block, popup_area);

    let total_fields = columns.len();
    let selected_field = selected_field.min(total_fields.saturating_sub(1));
    let max_label = columns.iter().map(|c| c.len()).max().unwrap_or(10).min(30);
    // Value display width: inner width minus label width minus ": " (2 chars) minus padding (2)
    let val_display_width = (inner.width as usize)
        .saturating_sub(max_label + 2 + 2)
        .max(10);

    // Reserve one row for the "+N more…" indicator when fields overflow
    let available = inner.height as usize;
    let max_fields = if total_fields > available {
        available.saturating_sub(1)
    } else {
        available
    };

    // Window the field list so the selected field is always visible even
    // when there are more fields than fit.
    let start = if selected_field >= max_fields {
        selected_field + 1 - max_fields
    } else {
        0
    };

    let mut lines: Vec<Line> = columns
        .iter()
        .zip(row.iter())
        .enumerate()
        .skip(start)
        .take(max_fields)
        .map(|(i, (col, val))| {
            // Sanitized for this one-line field display (control chars would
            // otherwise render oddly on a single line) — Value View (opened
            // via Enter/v from here) still shows the raw value.
            let raw_display = val.display();
            let val_text = crate::types::sanitize_cell_text(&raw_display);
            // Truncate long values
            let display_val = if val_text.chars().count() > val_display_width {
                let truncated: String = val_text
                    .chars()
                    .take(val_display_width.saturating_sub(1))
                    .collect();
                format!("{truncated}\u{2026}")
            } else {
                val_text.into_owned()
            };

            let is_selected = i == selected_field;
            let label_style = if is_selected {
                Style::default()
                    .fg(theme::fg_bright())
                    .bg(theme::highlight_bg())
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme::accent())
            };
            let val_style = if is_selected {
                Style::default()
                    .fg(theme::fg_bright())
                    .bg(theme::highlight_bg())
            } else if matches!(val, CellValue::Null) {
                Style::default()
                    .fg(theme::fg_dim())
                    .add_modifier(Modifier::ITALIC)
            } else {
                Style::default()
            };

            Line::from(vec![
                Span::styled(format!("{:>width$}: ", col, width = max_label), label_style),
                Span::styled(display_val, val_style),
            ])
        })
        .collect();

    let hidden_before = start;
    let hidden_after = total_fields.saturating_sub(start + max_fields);
    if hidden_before > 0 || hidden_after > 0 {
        lines.push(Line::from(Span::styled(
            format!("  \u{2191} {hidden_before} above \u{00b7} {hidden_after} below \u{2193}"),
            Style::default().fg(theme::fg_muted()),
        )));
    }

    let para = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .block(Block::default().padding(Padding::horizontal(1)));
    frame.render_widget(para, inner);
}

/// Render a `CellValue` for the Value View popup: JSON pretty-printed when
/// detected, blobs as a length + hex dump, everything else via `display()`.
/// Returns the multi-line text and whether it should use the NULL (dim
/// italic) style.
fn value_view_text(value: &CellValue) -> (String, bool) {
    match value {
        CellValue::Null => ("NULL".to_string(), true),
        CellValue::Text(s) => {
            let trimmed = s.trim_start();
            if (trimmed.starts_with('{') || trimmed.starts_with('['))
                && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(s)
                && let Ok(pretty) = serde_json::to_string_pretty(&parsed)
            {
                return (pretty, false);
            }
            (s.clone(), false)
        }
        CellValue::Blob { len, prefix } => (hex_dump(prefix, *len), false),
        other => (other.display().into_owned(), false),
    }
}

/// 16-bytes-per-row hex dump with an offset column, e.g.:
/// `00000010  41 42 43 ...                                   ABC`
fn hex_dump(prefix: &[u8], total_len: usize) -> String {
    let mut out = if prefix.len() < total_len {
        format!(
            "{total_len} bytes (showing first {} bytes)\n\n",
            prefix.len()
        )
    } else {
        format!("{total_len} bytes\n\n")
    };
    for (row_i, chunk) in prefix.chunks(16).enumerate() {
        let offset = row_i * 16;
        let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02x}")).collect();
        let hex_str = hex.join(" ");
        let ascii: String = chunk
            .iter()
            .map(|b| {
                if b.is_ascii_graphic() || *b == b' ' {
                    *b as char
                } else {
                    '.'
                }
            })
            .collect();
        out.push_str(&format!("{offset:08x}  {hex_str:<47}  {ascii}\n"));
    }
    out
}

/// Hard-wrap `text` into chunks of at most `width` chars, char-safe (never
/// byte-slices a multi-byte boundary) — used by `render_value_view` (B3) so
/// scroll math can be computed from the *rendered* line count instead of the
/// logical one. Splits on `\n` first (each logical line wraps independently),
/// then chunks each by `width`; an empty logical line becomes one empty
/// output line (not zero), so blank lines in the source aren't lost.
/// `width == 0` (degenerate terminal size) returns each logical line
/// unwrapped rather than looping forever.
fn wrap_lines(text: &str, width: usize) -> Vec<String> {
    text.lines()
        .flat_map(|line| {
            if width == 0 {
                return vec![line.to_string()];
            }
            let chars: Vec<char> = line.chars().collect();
            if chars.is_empty() {
                return vec![String::new()];
            }
            chars.chunks(width).map(|c| c.iter().collect()).collect()
        })
        .collect()
}

pub fn render_value_view(frame: &mut Frame, area: Rect, value_view: &ValueView) {
    let popup_w = (area.width * 80 / 100)
        .max(50)
        .min(area.width.saturating_sub(4));
    let popup_h = (area.height * 70 / 100)
        .max(10)
        .min(area.height.saturating_sub(4));

    let [vert] = Layout::vertical([Constraint::Length(popup_h)])
        .flex(Flex::Center)
        .areas(area);
    let [popup_area] = Layout::horizontal([Constraint::Length(popup_w)])
        .flex(Flex::Center)
        .areas(vert);

    frame.render_widget(Clear, popup_area);

    let is_blob = matches!(value_view.value, CellValue::Blob { .. });
    let kind = match &value_view.value {
        CellValue::Null => "NULL",
        CellValue::Integer(_) => "Integer",
        CellValue::Real(_) => "Real",
        CellValue::Text(_) => "Text",
        CellValue::Blob { .. } => "Blob",
    };
    // `s` (save full blob to file, 9) only ever does something for Blob
    // values — hidden from the hint for every other kind.
    let save_hint = if is_blob { " \u{b7} s: save" } else { "" };

    let block = Block::bordered()
        .border_type(BorderType::Double)
        .border_style(Style::default().fg(theme::dialog_border()))
        .style(Style::default().bg(theme::dialog_bg()).fg(theme::fg()))
        .title(format!(
            " Value View \u{00b7} {kind}  [j/k: scroll \u{b7} y: copy{save_hint} \u{b7} Esc: close] "
        ))
        .title_alignment(Alignment::Center);
    let inner = block.inner(popup_area).inner(Margin {
        horizontal: 1,
        vertical: 0,
    });
    frame.render_widget(block, popup_area);

    let (text, is_null) = value_view_text(&value_view.value);
    let style = if is_null {
        Style::default()
            .fg(theme::fg_dim())
            .add_modifier(Modifier::ITALIC)
    } else {
        Style::default().fg(theme::fg())
    };
    // (B3) Pre-wrap ourselves rather than letting `Paragraph::wrap` do it:
    // that hard-wraps *display* rows but `max_scroll` below needs to be
    // computed from that same rendered row count, not the logical line
    // count — otherwise a long single-line value (which wraps to hundreds of
    // rows) clamps `max_scroll` to 0 and everything past the first screen is
    // unreachable. The hex-dump path's lines are already short and
    // pre-formatted, so they pass through this unchanged in practice.
    let wrapped = wrap_lines(&text, inner.width as usize);
    let lines: Vec<Line> = if wrapped.is_empty() {
        vec![Line::from("")]
    } else {
        wrapped
            .into_iter()
            .map(|l| Line::from(Span::styled(l, style)))
            .collect()
    };

    let max_scroll = (lines.len() as u16).saturating_sub(inner.height);
    let scroll = value_view.scroll.min(max_scroll);

    // No `.wrap()` here — the text is already hard-wrapped to `inner.width`
    // above, and re-wrapping would double up with `max_scroll`'s row count.
    let para = Paragraph::new(lines).scroll((scroll, 0));
    frame.render_widget(para, inner);
}

pub fn render_help_overlay(frame: &mut Frame, area: Rect, scroll: u16) {
    let popup_w = area.width.saturating_sub(8).max(60).min(area.width);
    let popup_h = area.height.saturating_sub(4).max(20).min(area.height);

    let [vert] = Layout::vertical([Constraint::Length(popup_h)])
        .flex(Flex::Center)
        .areas(area);
    let [popup_area] = Layout::horizontal([Constraint::Length(popup_w)])
        .flex(Flex::Center)
        .areas(vert);

    frame.render_widget(Clear, popup_area);

    let block = Block::bordered()
        .border_type(BorderType::Plain)
        .border_style(Style::default().fg(theme::dialog_border()))
        .style(Style::default().bg(theme::dialog_bg()).fg(theme::fg()))
        .title(" Help  [j/k: scroll \u{b7} Esc: close] ")
        .title_style(
            Style::default()
                .fg(theme::accent())
                .add_modifier(Modifier::BOLD),
        )
        .title_alignment(Alignment::Center);

    let inner = block.inner(popup_area);
    frame.render_widget(block, popup_area);

    // Helper to build a section header line
    let section = |title: &'static str| -> Line<'static> {
        Line::from(Span::styled(
            title,
            Style::default()
                .fg(theme::accent())
                .add_modifier(Modifier::BOLD),
        ))
    };

    // Helper to build a keybinding line: key column (padded) + description
    let hint = |key: &'static str, desc: &'static str| -> Line<'static> {
        Line::from(vec![
            Span::styled(
                format!("  {key:<16}"),
                Style::default().fg(theme::accent_dim()),
            ),
            Span::styled(desc, Style::default().fg(theme::fg())),
        ])
    };

    let blank = Line::from("");

    let text = Text::from(vec![
        section("Global"),
        hint("Ctrl+D", "Quit dialog"),
        hint(
            "Ctrl+C",
            "Quit dialog (supersedes any other dialog/popup); quits immediately if already open",
        ),
        hint("? / F1", "Help screen"),
        hint(
            "E / Q / I",
            "Switch tabs from anywhere (not while the Query editor is focused)",
        ),
        hint(
            "Esc / Ctrl+C",
            "While a query/ANALYZE/exact-count is running: cancel it",
        ),
        Line::from(Span::styled(
            "  Read-only by default (SQLite rejects any write) \u{2014} shown as a \"read-only\" marker in Settings and the Explore info strip; pass --write to open writable and enable ANALYZE",
            Style::default().fg(theme::fg_dim()),
        )),
        blank.clone(),
        section("Top Bar"),
        hint("E", "Explore tab"),
        hint("Q", "Query tab"),
        hint("I", "Info/Settings tab"),
        hint("Enter", "Focus content"),
        hint("Tab", "Next pane"),
        hint("S-Tab", "Previous pane"),
        blank.clone(),
        section("Explore > Sidebar"),
        hint("j/k", "Navigate"),
        hint(
            "Enter",
            "Toggle/Load (or open Settings if no database is open)",
        ),
        hint("h/l", "Collapse/Expand"),
        hint("/", "Search tables & columns"),
        hint(
            "\u{2191}/\u{2193}",
            "Navigate while searching (letters still type)",
        ),
        hint("r / F5", "Refresh"),
        hint("Bksp", "Back \u{2014} undo the last FK jump"),
        blank.clone(),
        section("Explore > Detail"),
        hint("c", "Columns"),
        hint("p", "Preview"),
        hint("i", "Indexes"),
        hint("d", "DDL"),
        hint("s", "Stats (recompute)"),
        hint("a", "Analyze (Stats tab, confirm; disabled unless --write)"),
        hint("#", "Exact row count"),
        hint("j/k", "Scroll"),
        hint("Bksp", "Back \u{2014} undo the last FK jump"),
        hint("Enter", "Row detail (Preview) \u{b7} follow FK (Columns)"),
        Line::from(Span::styled(
            "  Triggers only support DDL (d) \u{2014} the other Detail tabs don't apply",
            Style::default().fg(theme::fg_dim()),
        )),
        Line::from(Span::styled(
            "  Columns tab TYPE markers: \u{00b7}gen(v)/\u{00b7}gen(s) = generated (virtual/stored), \u{00b7}hidden = virtual-table hidden column",
            Style::default().fg(theme::fg_dim()),
        )),
        blank.clone(),
        section("Explore > Preview (2a-2d)"),
        hint("j/k", "Scroll row"),
        hint("J/K", "Jump 20 rows"),
        hint("G / Home / End", "Last / first / last row"),
        hint("h/l", "Move cell cursor"),
        hint("0 / $", "First / last column"),
        hint("f", "Filter (server-side, all columns)"),
        hint("o", "Sort by current column (cycle)"),
        hint("g", "Follow FK from current cell"),
        hint("Bksp", "Back \u{2014} undo the last FK jump"),
        hint("v", "Value view (current cell)"),
        hint("y / Y", "Copy row / cell"),
        hint("Ctrl+E", "Export table (dialog)"),
        hint(
            "\u{25c2} / \u{25b8}",
            "Header markers: more columns hidden left/right",
        ),
        blank.clone(),
        section("Query > Editor"),
        hint(
            "Ctrl+R",
            "Run query (shadows vim redo \u{2014} use F5 if you need both)",
        ),
        hint("F5", "Run query (alternate)"),
        hint("Ctrl+S", "Save query (title `*` = unsaved changes)"),
        hint("Ctrl+L", "Load saved queries"),
        hint("Ctrl+P", "EXPLAIN query plan"),
        hint("Ctrl+H", "Toggle history (persists across restarts)"),
        hint(
            "F6",
            "Toggle history (alternate \u{2014} works even in Editor)",
        ),
        blank.clone(),
        section("Query > Editor autocomplete (Insert mode)"),
        hint(
            "(type)",
            "2+ chars suggest tables/views/keywords; `table.` suggests columns",
        ),
        hint("Tab / \u{2193}", "Next suggestion"),
        hint("S-Tab / \u{2191}", "Previous suggestion"),
        hint("Enter", "Accept suggestion"),
        hint("Esc", "Dismiss"),
        blank.clone(),
        section("Query > Results"),
        hint("j/k", "Scroll rows"),
        hint("J/K", "Jump 20 rows"),
        hint("G / Home / End", "Last / first / last row"),
        hint("h/l", "Move cell cursor"),
        hint("0 / $", "First / last column"),
        hint("n/N", "Next/Prev page (SELECT only)"),
        hint("f", "Filter loaded page (client-side)"),
        hint("o", "Sort loaded page by current column"),
        hint("Enter", "Row detail"),
        hint("v", "Value view (current cell)"),
        hint("y / Y", "Copy row / cell"),
        hint("Ctrl+Y", "Copy all results (TSV)"),
        hint("Ctrl+E", "Export dialog (CSV/JSON)"),
        hint("Ctrl+H / F6", "Toggle history"),
        hint(
            "\u{25c2} / \u{25b8}",
            "Header markers: more columns hidden left/right",
        ),
        blank.clone(),
        section("Query > History"),
        hint("j/k", "Navigate"),
        hint("Enter", "Load query"),
        hint("/", "Search (live filter, case-insensitive)"),
        hint("Esc", "While typing: cancel search \u{b7} otherwise: close"),
        blank.clone(),
        section("Row Detail popup"),
        hint("j/k", "Select field"),
        hint("Enter / v", "Open Value View for field"),
        hint("y", "Copy field"),
        hint("Esc / q", "Close"),
        blank.clone(),
        section("Value View popup"),
        hint("j/k", "Scroll"),
        hint("y", "Copy raw value"),
        hint(
            "s",
            "Save full blob to sqex_blob_<ts>.bin in the CWD (blob values only)",
        ),
        hint("Esc", "Close (back to Row Detail if opened from it)"),
        blank.clone(),
        section("Export Dialog"),
        hint("Tab", "Toggle CSV/JSON"),
        hint("\u{2190}/\u{2192}", "Move cursor in filename"),
        hint(
            "Enter",
            "Write file (or confirm overwrite if it already exists)",
        ),
        hint("Esc", "Cancel"),
        blank.clone(),
        section("Settings"),
        hint("e / Enter", "Edit database path"),
        hint("Enter", "Open selected recent (list non-empty)"),
        hint("Tab", "Complete path (while editing)"),
        hint("Esc", "Cancel edit / back to Tabs"),
        hint("j/k", "Select recent database"),
        hint(
            "d",
            "Delete selected recent (list non-empty, no confirmation)",
        ),
        Line::from(Span::styled(
            "  A recent whose file no longer exists on disk is marked \"(missing)\"",
            Style::default().fg(theme::fg_dim()),
        )),
        hint(
            "t",
            "Cycle theme: auto \u{2192} dark \u{2192} light (persisted)",
        ),
        hint("+/-", "Cycle page size (persisted)"),
        blank.clone(),
        section("Help"),
        hint("j/k", "Scroll (this screen)"),
        blank.clone(),
        Line::from(Span::styled(
            "  Esc closes any panel or dialog",
            Style::default().fg(theme::fg_dim()),
        )),
    ]);

    let max_scroll = (text.lines.len() as u16).saturating_sub(inner.height);
    let scroll = scroll.min(max_scroll);

    frame.render_widget(
        Paragraph::new(text)
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0))
            .block(Block::default().padding(Padding::horizontal(1))),
        inner,
    );
}

#[cfg(test)]
mod tests {
    use super::wrap_lines;

    #[test]
    fn wrap_lines_empty_string_yields_no_lines() {
        assert_eq!(wrap_lines("", 5), Vec::<String>::new());
    }

    #[test]
    fn wrap_lines_exact_width_line_is_one_chunk() {
        assert_eq!(wrap_lines("abcde", 5), vec!["abcde".to_string()]);
    }

    #[test]
    fn wrap_lines_over_width_line_splits_into_chunks() {
        assert_eq!(
            wrap_lines("abcdefgh", 5),
            vec!["abcde".to_string(), "fgh".to_string()]
        );
    }

    #[test]
    fn wrap_lines_multi_line_input_wraps_each_line_independently() {
        assert_eq!(
            wrap_lines("ab\ncdef", 2),
            vec!["ab".to_string(), "cd".to_string(), "ef".to_string()]
        );
    }

    #[test]
    fn wrap_lines_blank_line_in_the_middle_is_preserved() {
        assert_eq!(
            wrap_lines("a\n\nb", 5),
            vec!["a".to_string(), String::new(), "b".to_string()]
        );
    }

    #[test]
    fn wrap_lines_zero_width_returns_lines_unwrapped() {
        assert_eq!(wrap_lines("abcdef", 0), vec!["abcdef".to_string()]);
    }
}
