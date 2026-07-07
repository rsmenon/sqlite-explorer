use chrono::Local;
use edtui::{EditorStatusLine, EditorTheme, EditorView, LineNumbers, SyntaxHighlighter};
use ratatui::text::{Line, Span};
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Flex, Layout, Rect},
    style::{Modifier, Style},
    text::Text,
    widgets::{Block, BorderType, Cell, Clear, List, ListItem, Paragraph, Row, Table, Wrap},
};

use crate::app::{App, QueryPanel, filter_history_indices};
use crate::theme;
use crate::types::{CellValue, filtered_sorted_row_indices, sanitize_cell_text};

use super::{active_block, cached_column_widths, highlight_style, render_hint_bar};

pub fn render_query(app: &mut App, frame: &mut Frame, area: Rect) {
    let show_history = app.query.focus == QueryPanel::History;

    if show_history {
        // Three-pane: editor | results | history overlay
        let cols =
            Layout::horizontal([Constraint::Fill(1), Constraint::Percentage(35)]).split(area);
        render_query_main(app, frame, cols[0]);
        render_history_panel(app, frame, cols[1]);
    } else {
        render_query_main(app, frame, area);
    }

    // Saved queries popup rendered on top
    if app.query.saved_pane_visible {
        render_saved_pane(app, frame, area);
    }
}

fn render_query_main(app: &mut App, frame: &mut Frame, area: Rect) {
    let rows = Layout::vertical([Constraint::Percentage(35), Constraint::Fill(1)]).split(area);
    render_editor(app, frame, rows[0]);
    render_results(app, frame, rows[1]);
}

fn render_editor(app: &mut App, frame: &mut Frame, area: Rect) {
    let layout = Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).split(area);
    let (main, hint_area) = (layout[0], layout[1]);
    let focused = app.query.focus == QueryPanel::Editor;
    // Dirty indicator (4c): a loaded saved query whose editor content has
    // drifted shows `*` — Ctrl+S will overwrite it silently.
    let dirty = app.loaded_saved_query_id.is_some()
        && app.loaded_saved_query_sql.as_deref().map(str::trim)
            != Some(app.query.current_sql().trim());
    let title = if dirty { "SQL Editor *" } else { "SQL Editor" };
    let block = active_block(title, focused);
    let inner = block.inner(main);
    frame.render_widget(block, main);

    // Reverse video rather than an explicit cursor color pair (5): swaps
    // whatever fg/bg would otherwise render, so the cursor block reads as a
    // solid highlight in both light and dark terminals without needing a
    // dedicated ANSI color.
    let cursor_style = if focused {
        Style::default().add_modifier(Modifier::REVERSED)
    } else {
        Style::default()
    };
    let status_line = EditorStatusLine::default()
        .style_mode(
            // Same reverse-video trick as the cursor: `accent_dim` becomes
            // the badge's background once swapped, giving a solid "mode"
            // indicator without a separate contrast-fg token.
            Style::default()
                .fg(theme::accent_dim())
                .add_modifier(Modifier::REVERSED | Modifier::BOLD),
        )
        .style_line(
            // `fg()` (Reset), not `fg_dim()` — this line paints an explicit
            // `bg_elevated` background, and in the dark palette `fg_dim` is
            // the same DarkGray as `bg_elevated`, which made the status line
            // text invisible. `Reset` composes safely against any explicit
            // background (same trick used for dialog button chrome).
            Style::default().bg(theme::bg_elevated()).fg(theme::fg()),
        );

    let editor_theme = EditorTheme::default()
        // No background (2): the editor is a passive panel, so the
        // terminal's own background shows through.
        .base(Style::default().fg(theme::fg()))
        .cursor_style(cursor_style)
        .selection_style(
            Style::default()
                .bg(theme::bg_elevated())
                .fg(theme::fg_bright()),
        )
        .line_numbers_style(Style::default().fg(theme::fg_dim()))
        .status_line(status_line);

    let highlighter = SyntaxHighlighter::new(theme::syntax_theme_name(), "sql").ok();
    frame.render_widget(
        EditorView::new(&mut app.query.editor)
            .theme(editor_theme)
            .line_numbers(LineNumbers::Absolute)
            .syntax_highlighter(highlighter),
        inner,
    );

    // Autocomplete popup (4a), anchored under the cursor — rendered after the
    // editor so cursor_screen_position() reflects this frame.
    if app.query.completion_active
        && !app.query.completions.is_empty()
        && let Some(pos) = app.query.editor.cursor_screen_position()
    {
        render_completion_popup(app, frame, pos);
    }

    render_hint_bar(
        frame,
        hint_area,
        &[
            ("Ctrl+R", "Run"),
            ("F5", "Run"),
            ("Esc/Ctrl+C", "Cancel if running"),
            ("Ctrl+S", "Save"),
            ("Ctrl+L", "Load"),
            ("Ctrl+P", "Explain"),
            ("Ctrl+H", "History"),
            ("F6", "History"),
            ("Tab", "Results"),
            ("Esc", "Tabs"),
        ],
        focused,
    );
}

/// Floating completion list (4a): max 8 items, windowed so the selected item
/// is always visible; kind glyphs `T/V/C/K` in `fg_dim`. Prefers opening
/// below the cursor row, flips above when there's no room.
///
/// Polish (10): the matched prefix (`completion_partial`, case-insensitive)
/// is highlighted in accent within each label, and when there are more
/// candidates than the visible window, a dim `selected/total` footer line is
/// appended inside the popup.
fn render_completion_popup(app: &App, frame: &mut Frame, pos: ratatui::layout::Position) {
    let items = &app.query.completions;
    let selected = app.query.completion_selected;
    let total = app.query.completion_total;
    let visible = items.len().min(8);
    let show_footer = total > visible;
    let start = if selected >= visible {
        selected + 1 - visible
    } else {
        0
    };

    let label_w = items
        .iter()
        .skip(start)
        .take(visible)
        .map(|i| i.label.chars().count())
        .max()
        .unwrap_or(0) as u16;
    let footer_text = format!("{}/{}", selected + 1, total);
    let footer_w = if show_footer {
        footer_text.chars().count() as u16 + 2 // + borders
    } else {
        0
    };
    let frame_area = frame.area();
    let width = (label_w + 4).max(footer_w).min(frame_area.width); // glyph + space + borders
    let height = (visible as u16) + 2 + if show_footer { 1 } else { 0 };

    let x = pos.x.min(frame_area.width.saturating_sub(width));
    let below = pos.y.saturating_add(1);
    let y = if below.saturating_add(height) <= frame_area.height {
        below
    } else {
        pos.y.saturating_sub(height)
    };
    let area = Rect::new(x, y, width, height.min(frame_area.height));

    let partial_len = app.query.completion_partial.chars().count();
    let mut lines: Vec<Line> = items
        .iter()
        .enumerate()
        .skip(start)
        .take(visible)
        .map(|(i, item)| {
            let label_chars: Vec<char> = item.label.chars().collect();
            let hl_len = partial_len.min(label_chars.len());
            let matched: String = label_chars[..hl_len].iter().collect();
            let rest: String = label_chars[hl_len..].iter().collect();

            // Line::style (below, for the selected row) is applied *before*
            // spans render, so a span's own `fg` always wins over it — the
            // glyph must pick its highlighted color explicitly rather than
            // rely on `highlight_style()`'s fg_bright falling through, or a
            // selected `fg_dim` glyph on `highlight_bg` collides in dark
            // mode (both DarkGray).
            let glyph_fg = if i == selected {
                theme::fg_bright()
            } else {
                theme::fg_dim()
            };
            let mut spans = vec![Span::styled(
                format!("{} ", item.kind.glyph()),
                Style::default().fg(glyph_fg),
            )];
            if !matched.is_empty() {
                spans.push(Span::styled(
                    matched,
                    Style::default()
                        .fg(theme::accent())
                        .add_modifier(Modifier::BOLD),
                ));
            }
            spans.push(Span::styled(rest, Style::default().fg(theme::fg())));

            let line = Line::from(spans);
            if i == selected {
                line.style(highlight_style())
            } else {
                line
            }
        })
        .collect();

    if show_footer {
        lines.push(Line::from(Span::styled(
            format!(" {footer_text}"),
            Style::default().fg(theme::fg_muted()),
        )));
    }

    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .border_type(BorderType::Plain)
                .border_style(Style::default().fg(theme::dialog_border()))
                .style(Style::default().bg(theme::dialog_bg())),
        ),
        area,
    );
}

fn render_results(app: &mut App, frame: &mut Frame, area: Rect) {
    let layout = Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).split(area);
    let (main, hint_area) = (layout[0], layout[1]);
    let focused = app.query.focus == QueryPanel::Results;
    // 4c: row-action hints only make sense when there's a row to act on —
    // set inside the `Ok` arm below from the filtered/sorted view length.
    let mut has_rows = false;

    match &app.query.results {
        None => {
            frame.render_widget(
                Paragraph::new("Run a query with Ctrl+R")
                    .block(active_block("Results", focused))
                    .style(Style::default().fg(theme::fg_dim()))
                    .alignment(Alignment::Center),
                main,
            );
        }
        Some(Err(e)) => {
            let err_text = Text::from(e.as_str()).style(Style::default().fg(theme::err()));
            frame.render_widget(
                Paragraph::new(err_text)
                    .block(active_block("Error", focused))
                    .wrap(Wrap { trim: false }),
                main,
            );
        }
        Some(Ok(res)) => {
            // 2c: client-side, page-scoped filter/sort — `res.rows` itself is
            // never reordered; `view_indices[i]` is the original row index.
            let view_indices = filtered_sorted_row_indices(
                &res.rows,
                &app.query.results_filter,
                app.query.results_sort,
            );
            has_rows = !view_indices.is_empty();

            let page = app.query.current_page;
            let page_size = app.query.page_size;
            let row_count = res.rows.len();

            let title = if app.query.results_filter_editing {
                format!(
                    "Results \u{2014} Filter: {}\u{2588}",
                    app.query.results_filter_buf
                )
            } else {
                let base = if row_count == 0 {
                    "Results [0 rows]".to_string()
                } else {
                    let start = page * page_size + 1;
                    let end = page * page_size + row_count;
                    match app.query.total_rows {
                        Some(total) => format!("Results [rows {start}-{end} of {total}]"),
                        None => format!("Results [rows {start}-{end}]"),
                    }
                };
                let filtered_note = if !app.query.results_filter.is_empty() && row_count > 0 {
                    format!("  filtered {}/{row_count} (this page)", view_indices.len())
                } else {
                    String::new()
                };
                format!("{base}{filtered_note}  \u{2014} {}", app.query.status)
            };

            // Reserve a dim, right-aligned row-number gutter as the first
            // column (2a) — width sized for the largest row number this page
            // could show.
            let max_row_num = page * page_size + row_count;
            let gutter_width = (max_row_num.max(1).to_string().len() as u16) + 1;
            let grid_width = main.width.saturating_sub(gutter_width + 1);

            // Memoized (6b): the same (gen, grid_width, x_offset) combination
            // reuses the last computed widths instead of re-sampling every
            // cell's display() on every frame — a no-op hit while just
            // scrolling rows, since none of the three change.
            let (mut visible_cols, mut widths) = cached_column_widths(
                &mut app.query.results_width_cache,
                app.query.results_gen,
                grid_width,
                app.query.results_x,
                &res.columns,
                &res.rows,
                100,
            );

            // Keep the cell cursor in view: if it walked outside the visible
            // range, bump results_x. This is layout-driven (column visibility
            // depends on terminal width, which only render knows), so it's a
            // narrow, deliberate exception to "render never mutates" — see
            // CLAUDE.md. Business state (results, filters, sort) is untouched.
            let sel_col = app.query.sel_col.min(res.columns.len().saturating_sub(1));
            if !visible_cols.iter().any(|(ci, _)| *ci == sel_col) {
                app.query.results_x = sel_col;
                (visible_cols, widths) = cached_column_widths(
                    &mut app.query.results_width_cache,
                    app.query.results_gen,
                    grid_width,
                    sel_col,
                    &res.columns,
                    &res.rows,
                    100,
                );
            }

            let mut full_widths = vec![Constraint::Length(gutter_width)];
            full_widths.extend(widths);

            // (UX-E) Hidden-column indicators — see the matching comment in
            // ui/explore.rs::render_preview_content.
            let show_left_indicator = visible_cols.first().is_some_and(|(ci, _)| *ci > 0);
            let show_right_indicator = visible_cols
                .last()
                .is_some_and(|(ci, _)| *ci < res.columns.len().saturating_sub(1));
            let last_visible = visible_cols.len().saturating_sub(1);

            let header_cells: Vec<Cell> = std::iter::once(Cell::from(""))
                .chain(visible_cols.iter().enumerate().map(|(vis_i, (ci, name))| {
                    let sort_suffix = match app.query.results_sort {
                        Some((c, dir)) if c == *ci => format!(" {}", dir.arrow()),
                        _ => String::new(),
                    };
                    let mut text = format!("{name}{sort_suffix}");
                    if vis_i == 0 && show_left_indicator {
                        text = format!("\u{25c2} {text}");
                    }
                    if vis_i == last_visible && show_right_indicator {
                        text = format!("{text} \u{25b8}");
                    }
                    let mut style = Style::default()
                        .fg(theme::accent_dim())
                        .add_modifier(Modifier::BOLD);
                    if *ci == sel_col {
                        style = style.add_modifier(Modifier::UNDERLINED);
                    }
                    Cell::from(text).style(style)
                }))
                .collect();
            let header = Row::new(header_cells).height(1);

            let selected_view_idx = app.query.results_state.selected();
            let gutter_num_width = (gutter_width as usize).saturating_sub(1);
            let rows: Vec<Row> = view_indices
                .iter()
                .enumerate()
                .map(|(view_idx, &orig_idx)| {
                    let row_num = page * page_size + orig_idx + 1;
                    let is_row_selected = selected_view_idx == Some(view_idx);
                    let gutter_cell = Cell::from(format!("{row_num:>gutter_num_width$}"))
                        .style(Style::default().fg(theme::fg_dim()));
                    let row_data = &res.rows[orig_idx];
                    let data_cells = visible_cols.iter().map(move |(ci, _)| {
                        let cell = row_data.get(*ci);
                        let is_null = matches!(cell, Some(CellValue::Null));
                        let text = cell
                            .map(|c| sanitize_cell_text(&c.display()).into_owned())
                            .unwrap_or_default();
                        let style = if is_row_selected && *ci == sel_col {
                            highlight_style()
                        } else if is_row_selected {
                            Style::default().bg(theme::highlight_bg())
                        } else if is_null {
                            Style::default()
                                .fg(theme::fg_dim())
                                .add_modifier(Modifier::ITALIC)
                        } else {
                            Style::default()
                        };
                        Cell::from(text).style(style)
                    });
                    Row::new(std::iter::once(gutter_cell).chain(data_cells))
                })
                .collect();

            let table = Table::new(rows, full_widths)
                .header(header)
                .block(active_block(&title, focused))
                .column_spacing(1);

            frame.render_stateful_widget(table, main, &mut app.query.results_state);
        }
    }

    // 4c: build the hint list conditionally rather than always showing the
    // full set — `n/N` only when pagination is actually available, and the
    // row-action hints only when there's a row in the current view to act on.
    let mut hints: Vec<(&str, &str)> = vec![
        ("j/k", "Scroll"),
        ("J/K/G", "Jump"),
        ("Home/End", "First/last row"),
        ("h/l", "Column"),
        ("0/$", "First/last col"),
    ];
    if app.query.paginatable {
        hints.push(("n/N", "Page"));
    }
    if has_rows {
        hints.extend([
            ("f", "Filter page"),
            ("o", "Sort page"),
            ("Enter", "Row detail"),
            ("v", "Value view"),
            ("y", "Copy row"),
            ("Y", "Copy cell"),
        ]);
    }
    hints.extend([
        ("Ctrl+Y", "Copy all"),
        ("Ctrl+E", "Export"),
        ("Ctrl+H", "History"),
        ("F6", "History"),
        ("S-Tab", "\u{2190} Editor"),
        ("Esc", "Tabs"),
    ]);
    render_hint_bar(frame, hint_area, &hints, focused);
}

/// Render a history timestamp for display (7): time-only ("HH:MM:SS") when
/// its date portion matches `today` ("YYYY-MM-DD"), otherwise the full
/// "YYYY-MM-DD HH:MM:SS" string unchanged. Malformed input (no space
/// separator) passes through unchanged too.
fn history_display_ts<'a>(ts: &'a str, today: &str) -> &'a str {
    match ts.split_once(' ') {
        Some((date, time)) if date == today => time,
        _ => ts,
    }
}

fn render_history_panel(app: &mut App, frame: &mut Frame, area: Rect) {
    let layout = Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).split(area);
    let (main, hint_area) = (layout[0], layout[1]);
    let focused = app.query.focus == QueryPanel::History;

    // (`/` search) `view_indices[i]` is the original index into `app.query.history`
    // — resolved the same way j/k navigation and Enter-to-load do.
    let view_indices = filter_history_indices(&app.query.history, &app.query.history_filter);

    let title = if app.query.history_filter_editing {
        format!(
            "History \u{2014} Filter: {}\u{2588}",
            app.query.history_filter_buf
        )
    } else if !app.query.history_filter.is_empty() {
        format!(
            "History [{}/{}]",
            view_indices.len(),
            app.query.history.len()
        )
    } else {
        format!("History [{}]", app.query.history.len())
    };

    let hints: &[(&str, &str)] = &[
        ("/", "Search"),
        ("j/k", "Navigate"),
        ("Enter", "Load query"),
        ("Esc", "Close"),
    ];

    if app.query.history.is_empty() {
        let list = List::new(Vec::<ListItem>::new()).block(active_block(&title, focused));
        frame.render_stateful_widget(list, main, &mut app.query.history_state);
        let inner_y = main.y + main.height / 2;
        if inner_y < main.y + main.height {
            let msg_area = Rect::new(main.x, inner_y, main.width, 1);
            frame.render_widget(
                Paragraph::new("No queries run yet")
                    .style(Style::default().fg(theme::fg_dim()))
                    .alignment(Alignment::Center),
                msg_area,
            );
        }
        render_hint_bar(frame, hint_area, hints, focused);
        return;
    }

    if view_indices.is_empty() {
        // A filter is active but matches nothing — distinct from the
        // "no history at all" message above.
        let list = List::new(Vec::<ListItem>::new()).block(active_block(&title, focused));
        frame.render_stateful_widget(list, main, &mut app.query.history_state);
        let inner_y = main.y + main.height / 2;
        if inner_y < main.y + main.height {
            let msg_area = Rect::new(main.x, inner_y, main.width, 1);
            frame.render_widget(
                Paragraph::new("No matching history entries")
                    .style(Style::default().fg(theme::fg_dim()))
                    .alignment(Alignment::Center),
                msg_area,
            );
        }
        render_hint_bar(frame, hint_area, hints, focused);
        return;
    }

    // History timestamps are always stored in full "%Y-%m-%d %H:%M:%S" form
    // (7); shorten to time-only here when the date is today, so the common
    // case stays compact without losing the date for older entries.
    let today = Local::now().format("%Y-%m-%d").to_string();
    let items: Vec<ListItem> = view_indices
        .iter()
        .filter_map(|&i| app.query.history.get(i))
        .map(|h| {
            let icon = if h.success { "✓" } else { "✗" };
            let icon_style = if h.success {
                Style::default().fg(theme::ok())
            } else {
                Style::default().fg(theme::err())
            };
            let first_line = h
                .query
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(60)
                .collect::<String>();
            // Char count, not byte length (`.len()`) — a multi-byte query
            // under 60 *chars* but over 60 *bytes* must not get a spurious
            // "…" with nothing actually cut off.
            let truncated = if h.query.lines().count() > 1 || h.query.chars().count() > 60 {
                format!("{first_line}…")
            } else {
                first_line
            };
            ListItem::new(Line::from(vec![
                Span::styled(format!("{icon} "), icon_style),
                Span::styled(
                    history_display_ts(&h.timestamp, &today),
                    Style::default().fg(theme::fg_dim()),
                ),
                Span::raw("  "),
                Span::raw(truncated),
            ]))
        })
        .collect();

    let list = List::new(items)
        .block(active_block(&title, focused))
        .highlight_style(highlight_style())
        .highlight_symbol("▶ ");

    frame.render_stateful_widget(list, main, &mut app.query.history_state);
    render_hint_bar(frame, hint_area, hints, focused);
}

fn render_saved_pane(app: &mut App, frame: &mut Frame, area: Rect) {
    // Center popup: 70% width, up to 20 rows + borders + hint
    let popup_w = (area.width * 70 / 100)
        .max(50)
        .min(area.width.saturating_sub(4));
    let list_h = (app.query.saved_queries.len() as u16 + 2).clamp(5, 20);
    let popup_h = (list_h + 4).min(area.height.saturating_sub(4)); // list + title + hint + hint bar

    let [vert] = Layout::vertical([Constraint::Length(popup_h)])
        .flex(Flex::Center)
        .areas(area);
    let [popup_area] = Layout::horizontal([Constraint::Length(popup_w)])
        .flex(Flex::Center)
        .areas(vert);

    frame.render_widget(Clear, popup_area);

    let title = if app.query.saved_queries.is_empty() {
        " Saved Queries ".to_string()
    } else {
        format!(" Saved Queries [{}] ", app.query.saved_queries.len())
    };

    let block = Block::bordered()
        .border_type(BorderType::Plain)
        .border_style(Style::default().fg(theme::dialog_border()))
        .style(Style::default().bg(theme::dialog_bg()).fg(theme::fg()))
        .title(title)
        .title_style(Style::default().fg(theme::accent_dim()))
        .title_alignment(Alignment::Center);

    let inner = block.inner(popup_area);
    frame.render_widget(block, popup_area);

    // Split inner into list area + hint bar
    let inner_rows = Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).split(inner);
    let (list_area, hint_area) = (inner_rows[0], inner_rows[1]);

    if app.query.saved_queries.is_empty() {
        frame.render_widget(
            Paragraph::new("No saved queries for this database")
                .style(Style::default().fg(theme::fg_dim()))
                .alignment(Alignment::Center),
            list_area,
        );
    } else {
        let selected = app.query.saved_pane_selected;
        let editing = app.query.saved_pane_editing;
        let edit_buf = app.query.saved_pane_edit_buf.clone();
        let delete_confirm = app.query.saved_pane_delete_confirm;

        let items: Vec<ListItem> = app
            .query
            .saved_queries
            .iter()
            .enumerate()
            .map(|(i, sq)| {
                let is_selected = i == selected;

                // Title part
                let title_span = if is_selected && editing {
                    Span::styled(
                        format!("[{}▌]", edit_buf),
                        Style::default()
                            .fg(theme::fg_bright())
                            .add_modifier(Modifier::BOLD),
                    )
                } else if is_selected && delete_confirm {
                    Span::styled(
                        format!("{}  [press d again to delete]", sq.title),
                        Style::default()
                            .fg(theme::err())
                            .add_modifier(Modifier::BOLD),
                    )
                } else {
                    Span::styled(
                        sq.title.clone(),
                        Style::default()
                            .fg(theme::fg_bright())
                            .add_modifier(Modifier::BOLD),
                    )
                };

                // SQL preview (first line, truncated)
                let sql_preview: String = sq
                    .sql
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(40)
                    .collect();
                // Char count, not byte length — see the matching comment in
                // `render_history_panel`.
                let sql_truncated = if sq.sql.lines().count() > 1 || sq.sql.chars().count() > 40 {
                    format!("{sql_preview}…")
                } else {
                    sql_preview
                };

                // Date
                let date_str = sq.saved_at.chars().take(10).collect::<String>();

                ListItem::new(Line::from(vec![
                    title_span,
                    Span::styled("  ", Style::default()),
                    Span::styled(sql_truncated, Style::default().fg(theme::fg_dim())),
                    Span::styled("  ", Style::default()),
                    Span::styled(date_str, Style::default().fg(theme::fg_muted())),
                ]))
            })
            .collect();

        let mut list_state = ratatui::widgets::ListState::default();
        list_state.select(Some(selected));

        let list = List::new(items)
            .block(Block::default())
            .highlight_style(highlight_style())
            .highlight_symbol("▶ ");

        frame.render_stateful_widget(list, list_area, &mut list_state);
    }

    // Hint bar inside popup (always show)
    let hints: &[(&str, &str)] = if app.query.saved_pane_editing {
        &[("Enter", "Confirm"), ("Esc", "Cancel")]
    } else if app.query.saved_pane_delete_confirm {
        &[("d", "Confirm delete"), ("Esc", "Cancel")]
    } else {
        &[
            ("j/k", "Navigate"),
            ("Enter", "Load"),
            ("e", "Edit title"),
            ("d", "Delete"),
            ("Esc", "Close"),
        ]
    };

    let spans: Vec<Span> = hints
        .iter()
        .flat_map(|(key, desc)| {
            vec![
                Span::styled(format!(" {key}"), Style::default().fg(theme::accent_dim())),
                Span::styled(format!(": {desc}  "), Style::default().fg(theme::fg_dim())),
            ]
        })
        .collect();
    frame.render_widget(Paragraph::new(Line::from(spans)), hint_area);
}

#[cfg(test)]
mod tests {
    use super::history_display_ts;

    #[test]
    fn history_display_ts_shortens_todays_date() {
        assert_eq!(
            history_display_ts("2026-07-05 14:22:01", "2026-07-05"),
            "14:22:01"
        );
    }

    #[test]
    fn history_display_ts_keeps_full_string_for_other_days() {
        assert_eq!(
            history_display_ts("2026-07-04 09:00:00", "2026-07-05"),
            "2026-07-04 09:00:00"
        );
    }

    #[test]
    fn history_display_ts_passes_through_malformed_input() {
        // No space separator (e.g. a legacy time-only entry) — pass through
        // unchanged rather than panicking or mangling it.
        assert_eq!(history_display_ts("14:22:01", "2026-07-05"), "14:22:01");
        assert_eq!(history_display_ts("", "2026-07-05"), "");
    }
}
