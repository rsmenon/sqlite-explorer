use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Margin, Rect},
    style::{Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, BorderType, Cell, List, ListItem, Paragraph, Row, Table, Wrap},
};

use crate::app::{App, ExplorePanel, RightTab, SidebarItem, SidebarSection};
use crate::theme;
use crate::types::{CellValue, ColumnKind, ForeignKey, PreviewFilter, sanitize_cell_text};

use super::{active_block, cached_column_widths, db_filename, highlight_style, render_hint_bar};

pub fn render_explore(app: &mut App, frame: &mut Frame, area: Rect) {
    let cols = Layout::horizontal([Constraint::Percentage(28), Constraint::Fill(1)]).split(area);

    render_sidebar(app, frame, cols[0]);
    render_right_panel(app, frame, cols[1]);
}

/// Sidebar spans for a table/view name (8): plain name, plus a dim
/// `  · col: <name>` suffix when `match_col` is `Some` (a search matched
/// this item only via one of its columns, not its own name).
fn sidebar_name_spans<'a>(name: &'a str, match_col: &'a Option<String>) -> Vec<Span<'a>> {
    let mut spans = vec![Span::styled(
        format!("   {name}"),
        Style::default().fg(theme::fg()),
    )];
    if let Some(col) = match_col {
        spans.push(Span::styled(
            format!("  \u{00b7} col: {col}"),
            Style::default().fg(theme::fg_dim()),
        ));
    }
    spans
}

fn render_sidebar(app: &mut App, frame: &mut Frame, area: Rect) {
    // Reserve bottom row for hint bar
    let layout = Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).split(area);
    let (main, hint_area) = (layout[0], layout[1]);
    let focused = app.explore.focus == ExplorePanel::Sidebar;

    let title = if app.explore.search_mode {
        format!("/ {}_", app.explore.search)
    } else if !app.explore.search.is_empty() {
        let item_count = app
            .explore
            .sidebar_items
            .iter()
            .filter(|i| !matches!(i, SidebarItem::SectionHeader(_)))
            .count();
        format!("Explore [{item_count} matches]")
    } else {
        "Explore".to_string()
    };

    // No background: the sidebar is a passive panel, so it lets the
    // terminal's own background show through (2) rather than painting a
    // fixed color that clashes on light-background terminals.
    let sidebar_block = active_block(&title, focused);

    // Empty state: no DB open
    if app.db.is_none() {
        let list = List::new(Vec::<ListItem>::new()).block(sidebar_block);
        frame.render_stateful_widget(list, main, &mut app.explore.list_state);
        let recents_count = app.settings.recents.len();
        let msg_text = if recents_count > 0 {
            format!(
                "No database open\nEnter: open a database\n{recents_count} recent database{}",
                if recents_count == 1 { "" } else { "s" }
            )
        } else {
            "No database open\nEnter: open a database".to_string()
        };
        let msg_height = msg_text.lines().count() as u16;
        let msg = Paragraph::new(msg_text)
            .style(Style::default().fg(theme::fg_dim()))
            .alignment(Alignment::Center);
        // Render message centered inside the block's inner area (not over
        // the borders — the sidebar is narrow, so the text is stacked).
        let inner_x = main.x + 1;
        let inner_w = main.width.saturating_sub(2);
        let inner_y = main.y + (main.height / 2).saturating_sub(msg_height / 2);
        if inner_w > 0 && inner_y + msg_height < main.y + main.height {
            let msg_area = Rect::new(inner_x, inner_y, inner_w, msg_height);
            frame.render_widget(msg, msg_area);
        }
        if app.explore.search_mode {
            render_hint_bar(
                frame,
                hint_area,
                &[("Enter", "Confirm"), ("Esc", "Cancel")],
                focused,
            );
        } else {
            render_hint_bar(
                frame,
                hint_area,
                &[
                    ("j/k", "Navigate"),
                    ("Enter", "Toggle/Load"),
                    ("h/l", "Collapse/Expand"),
                    ("/", "Search"),
                    ("Bksp", "Back"),
                    ("Tab", "Detail"),
                    ("r", "Refresh"),
                    ("Esc", "Tabs"),
                ],
                focused,
            );
        }
        return;
    }

    // Empty state: search active but no matches
    let all_headers = app
        .explore
        .sidebar_items
        .iter()
        .all(|i| matches!(i, SidebarItem::SectionHeader(_)));
    if !app.explore.search.is_empty() && all_headers {
        let list = List::new(Vec::<ListItem>::new()).block(sidebar_block);
        frame.render_stateful_widget(list, main, &mut app.explore.list_state);
        let no_match_msg = format!("No matches for '{}'", app.explore.search);
        let msg = Paragraph::new(no_match_msg)
            .style(Style::default().fg(theme::fg_dim()))
            .alignment(Alignment::Center);
        let inner_y = main.y + main.height / 2;
        if inner_y < main.y + main.height {
            let msg_area = Rect::new(main.x, inner_y, main.width, 1);
            frame.render_widget(msg, msg_area);
        }
        if app.explore.search_mode {
            render_hint_bar(
                frame,
                hint_area,
                &[("Enter", "Confirm"), ("Esc", "Cancel")],
                focused,
            );
        } else {
            render_hint_bar(
                frame,
                hint_area,
                &[
                    ("j/k", "Navigate"),
                    ("Enter", "Toggle/Load"),
                    ("h/l", "Collapse/Expand"),
                    ("/", "Search"),
                    ("Bksp", "Back"),
                    ("Tab", "Detail"),
                    ("r", "Refresh"),
                    ("Esc", "Tabs"),
                ],
                focused,
            );
        }
        return;
    }

    let items: Vec<ListItem> = app
        .explore
        .sidebar_items
        .iter()
        .zip(app.explore.sidebar_match_column.iter())
        .map(|(item, match_col)| match item {
            SidebarItem::SectionHeader(section) => {
                let (label, collapsed) = match section {
                    SidebarSection::Pragmas => ("Pragmas", app.explore.pragmas_collapsed),
                    SidebarSection::Tables => ("Tables", app.explore.tables_collapsed),
                    SidebarSection::Views => ("Views", app.explore.views_collapsed),
                    SidebarSection::Triggers => ("Triggers", app.explore.triggers_collapsed),
                };
                let icon = if collapsed { "\u{25b6}" } else { "\u{25bc}" };
                ListItem::new(Line::from(vec![Span::styled(
                    format!(" {icon} {label}"),
                    Style::default()
                        .fg(theme::fg_dim())
                        .add_modifier(Modifier::ITALIC),
                )]))
            }
            SidebarItem::Pragma(idx) => {
                if let Some(p) = app.explore.pragmas.get(*idx) {
                    ListItem::new(Line::from(vec![
                        Span::styled(format!("   {}", p.name), Style::default().fg(theme::fg())),
                        Span::styled(
                            format!(": {}", p.value),
                            Style::default().fg(theme::fg_dim()),
                        ),
                    ]))
                } else {
                    ListItem::new("")
                }
            }
            SidebarItem::Table(idx) => {
                if let Some(t) = app.explore.tables.get(*idx) {
                    ListItem::new(Line::from(sidebar_name_spans(&t.name, match_col)))
                } else {
                    ListItem::new("")
                }
            }
            SidebarItem::View(idx) => {
                if let Some(v) = app.explore.views.get(*idx) {
                    ListItem::new(Line::from(sidebar_name_spans(&v.name, match_col)))
                } else {
                    ListItem::new("")
                }
            }
            SidebarItem::Trigger(idx) => {
                if let Some(name) = app.explore.triggers.get(*idx) {
                    ListItem::new(Line::from(vec![Span::styled(
                        format!("   {}", name),
                        Style::default().fg(theme::fg()),
                    )]))
                } else {
                    ListItem::new("")
                }
            }
        })
        .collect();

    let list = List::new(items)
        .block(active_block(&title, focused))
        .highlight_style(highlight_style())
        .highlight_symbol("  ");

    frame.render_stateful_widget(list, main, &mut app.explore.list_state);

    // Hint bar
    if app.explore.search_mode {
        render_hint_bar(
            frame,
            hint_area,
            &[("Enter", "Confirm"), ("Esc", "Cancel")],
            focused,
        );
    } else {
        render_hint_bar(
            frame,
            hint_area,
            &[
                ("j/k", "Navigate"),
                ("Enter", "Toggle/Load"),
                ("h/l", "Collapse/Expand"),
                ("/", "Search"),
                ("Tab", "Detail"),
                ("r", "Refresh"),
                ("Esc", "Tabs"),
            ],
            focused,
        );
    }
}

fn render_right_panel(app: &mut App, frame: &mut Frame, area: Rect) {
    // Reserve bottom row for hint bar
    let layout = Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).split(area);
    let (main, hint_area) = (layout[0], layout[1]);
    let focused = app.explore.focus == ExplorePanel::Detail;

    match app.explore.selected_sidebar_item().copied() {
        Some(SidebarItem::Pragma(idx)) => {
            // Breadcrumb above pragma block
            let pragma_layout =
                Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).split(main);
            let db_name = app
                .db
                .as_ref()
                .map(|db| db_filename(&db.path))
                .unwrap_or("—");
            let pragma_name = app
                .explore
                .pragmas
                .get(idx)
                .map(|p| p.name.as_str())
                .unwrap_or("—");
            render_breadcrumb(frame, pragma_layout[0], db_name, pragma_name, None);
            render_pragma_detail(app, frame, pragma_layout[1], focused, idx);
            render_hint_bar(
                frame,
                hint_area,
                &[("S-Tab", "\u{2190} Sidebar"), ("Esc", "Tabs")],
                focused,
            );
        }
        Some(item @ (SidebarItem::Table(_) | SidebarItem::View(_) | SidebarItem::Trigger(_))) => {
            render_table_detail(app, frame, main);
            // A trigger only ever shows DDL (B6) — none of the other tabs'
            // keys apply, so the hint bar must not advertise them.
            let hints: &[(&str, &str)] = if matches!(item, SidebarItem::Trigger(_)) {
                &[("d", "DDL"), ("S-Tab", "\u{2190} Sidebar"), ("Esc", "Tabs")]
            } else {
                match app.explore.right_tab {
                    RightTab::Columns => &[
                        ("j/k", "Scroll"),
                        ("Enter", "Follow FK"),
                        ("Bksp", "Back"),
                        ("c", "Columns"),
                        ("p", "Preview"),
                        ("i", "Indexes"),
                        ("d", "DDL"),
                        ("s", "Stats"),
                        ("#", "Exact count"),
                        ("Ctrl+E", "Export"),
                        ("S-Tab", "\u{2190} Sidebar"),
                        ("Esc", "Tabs"),
                    ],
                    RightTab::Preview => &[
                        ("j/k", "Scroll"),
                        ("J/K/G", "Jump"),
                        ("Home/End", "First/last row"),
                        ("h/l", "Column"),
                        ("0/$", "First/last col"),
                        ("f", "Filter"),
                        ("o", "Sort"),
                        ("g", "Follow FK"),
                        ("Bksp", "Back"),
                        ("Enter", "Row detail"),
                        ("v", "Value view"),
                        ("y", "Copy row"),
                        ("Y", "Copy cell"),
                        ("c", "Columns"),
                        ("p", "Preview"),
                        ("i", "Indexes"),
                        ("d", "DDL"),
                        ("s", "Stats"),
                        ("#", "Exact count"),
                        ("Ctrl+E", "Export"),
                        ("S-Tab", "\u{2190} Sidebar"),
                        ("Esc", "Tabs"),
                    ],
                    RightTab::Indexes => &[
                        ("c", "Columns"),
                        ("p", "Preview"),
                        ("i", "Indexes"),
                        ("d", "DDL"),
                        ("s", "Stats"),
                        ("#", "Exact count"),
                        ("Ctrl+E", "Export"),
                        ("Bksp", "Back"),
                        ("S-Tab", "\u{2190} Sidebar"),
                        ("Esc", "Tabs"),
                    ],
                    RightTab::Ddl => &[
                        ("c", "Columns"),
                        ("p", "Preview"),
                        ("i", "Indexes"),
                        ("d", "DDL"),
                        ("s", "Stats"),
                        ("#", "Exact count"),
                        ("Ctrl+E", "Export"),
                        ("Bksp", "Back"),
                        ("S-Tab", "\u{2190} Sidebar"),
                        ("Esc", "Tabs"),
                    ],
                    RightTab::Stats => &[
                        ("s", "Recompute"),
                        ("a", "Analyze"),
                        ("c", "Columns"),
                        ("p", "Preview"),
                        ("i", "Indexes"),
                        ("d", "DDL"),
                        ("#", "Exact count"),
                        ("Ctrl+E", "Export"),
                        ("Bksp", "Back"),
                        ("S-Tab", "\u{2190} Sidebar"),
                        ("Esc", "Tabs"),
                    ],
                }
            };
            render_hint_bar(frame, hint_area, hints, focused);
        }
        _ => {
            render_empty_detail(frame, main, focused);
            render_hint_bar(
                frame,
                hint_area,
                &[("S-Tab", "\u{2190} Sidebar"), ("Esc", "Tabs")],
                focused,
            );
        }
    }
}

fn pragma_description(name: &str) -> &'static str {
    match name {
        "journal_mode" => {
            "Controls the journal mode for database transactions. Common values: delete, truncate, persist, memory, wal, off. WAL mode improves concurrency."
        }
        "page_size" => {
            "The page size of the database in bytes. Must be a power of two between 512 and 65536. Set before the database is created; cannot be changed afterward."
        }
        "page_count" => {
            "The total number of pages in the database file. Multiply by page_size to get the file size."
        }
        "cache_size" => {
            "The maximum number of database pages held in memory at once. Negative values set the cache in kibibytes. Default is -2000 (2 MiB)."
        }
        "encoding" => {
            "The text encoding for the database. One of UTF-8, UTF-16, UTF-16le, or UTF-16be. Set at database creation; read-only afterward."
        }
        "foreign_keys" => {
            "Enables (1) or disables (0) enforcement of foreign key constraints. Disabled by default for compatibility; enable for data integrity."
        }
        "auto_vacuum" => {
            "Controls automatic reclamation of freed pages. 0 = none, 1 = full (on every VACUUM), 2 = incremental (via incremental_vacuum pragma)."
        }
        "synchronous" => {
            "Controls how aggressively SQLite syncs to disk. 0 = off, 1 = normal, 2 = full, 3 = extra. Lower values are faster but less safe on power loss."
        }
        "temp_store" => {
            "Where temporary tables and indices are stored. 0 = default, 1 = file, 2 = memory."
        }
        "wal_autocheckpoint" => {
            "In WAL mode, automatically checkpoint after this many pages are written. 0 disables auto-checkpointing. Default is 1000."
        }
        "busy_timeout" => {
            "Milliseconds to wait when the database is locked before returning SQLITE_BUSY. 0 means return immediately."
        }
        "freelist_count" => {
            "The number of unused pages in the database file. These can be reclaimed with VACUUM."
        }
        "max_page_count" => {
            "The maximum number of pages the database file is allowed to grow to. 0 means no limit."
        }
        "mmap_size" => {
            "The maximum number of bytes used for memory-mapped I/O. 0 disables mmap. Larger values can improve read performance on some systems."
        }
        "secure_delete" => {
            "When enabled (1), deleted content is overwritten with zeros. Prevents recovery of deleted data. Disabled by default for performance."
        }
        "recursive_triggers" => {
            "When enabled (1), triggers can fire other triggers recursively. Disabled by default. Infinite recursion is prevented by the max_trigger_depth limit."
        }
        _ => "No description available.",
    }
}

/// Format a count with thousands separators, e.g. `12345` -> `"12,345"`.
fn format_thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    let len = digits.len();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Builds the row-count portion of the info strip: `~12,340 rows` (dim `~`)
/// for an inexact estimate, `12,340 rows` for an exact count (post `#`), or
/// `? rows` when unknown.
fn row_count_spans(count: Option<u64>, exact: bool) -> Vec<Span<'static>> {
    match count {
        Some(n) => {
            let text = format!("{} rows", format_thousands(n));
            if exact {
                vec![Span::styled(text, Style::default().fg(theme::fg_dim()))]
            } else {
                vec![
                    Span::styled("~", Style::default().fg(theme::fg_muted())),
                    Span::styled(text, Style::default().fg(theme::fg_dim())),
                ]
            }
        }
        None => vec![Span::styled(
            "? rows".to_string(),
            Style::default().fg(theme::fg_dim()),
        )],
    }
}

/// Renders a single breadcrumb line: " ⬡ <db>  ›  <item_name>[suffix]"
/// `suffix` is an optional dim string appended after the item name, e.g. " (view)".
fn render_breadcrumb(
    frame: &mut Frame,
    area: Rect,
    db_name: &str,
    item_name: &str,
    suffix: Option<&str>,
) {
    let mut spans = vec![
        Span::styled(format!(" {db_name}"), Style::default().fg(theme::fg_dim())),
        Span::styled("  \u{203a}  ", Style::default().fg(theme::fg_mid())),
        Span::styled(
            item_name.to_string(),
            Style::default()
                .fg(theme::accent_dim())
                .add_modifier(Modifier::BOLD),
        ),
    ];
    if let Some(s) = suffix {
        spans.push(Span::styled(
            s.to_string(),
            Style::default().fg(theme::fg_dim()),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_pragma_detail(app: &App, frame: &mut Frame, area: Rect, focused: bool, idx: usize) {
    let Some(p) = app.explore.pragmas.get(idx) else {
        render_empty_detail(frame, area, focused);
        return;
    };

    let pragma_title = format!("Pragma: {}", p.name);
    let block = active_block(&pragma_title, focused).title_alignment(Alignment::Center);

    let inner = block.inner(area).inner(Margin {
        horizontal: 1,
        vertical: 1,
    });
    frame.render_widget(block, area);

    let desc = pragma_description(&p.name);

    let mut lines: Vec<Line> = vec![
        Line::from(vec![
            Span::styled("Name:  ", Style::default().fg(theme::fg_dim())),
            Span::styled(p.name.clone(), Style::default().fg(theme::accent())),
        ]),
        Line::from(vec![
            Span::styled("Value: ", Style::default().fg(theme::fg_dim())),
            Span::styled(
                if p.value.is_empty() {
                    "(empty)".to_string()
                } else {
                    p.value.clone()
                },
                Style::default().fg(theme::fg()),
            ),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "Description:",
            Style::default().fg(theme::fg_dim()),
        )),
    ];

    // Wrap description text to fit the inner width
    let wrap_width = inner.width.saturating_sub(2) as usize;
    if wrap_width > 0 {
        let mut remaining = desc;
        while !remaining.is_empty() {
            let (chunk, rest) = if remaining.chars().count() <= wrap_width {
                (remaining, "")
            } else {
                // Find the byte offset of the char at position `wrap_width`
                let byte_limit = remaining
                    .char_indices()
                    .nth(wrap_width)
                    .map_or(remaining.len(), |(i, _)| i);
                let split_at = remaining[..byte_limit]
                    .rfind(' ')
                    .unwrap_or(byte_limit.min(remaining.len()));
                (
                    &remaining[..split_at],
                    remaining[split_at..].trim_start_matches(' '),
                )
            };
            lines.push(Line::from(Span::styled(
                chunk,
                Style::default().fg(theme::fg()),
            )));
            remaining = rest;
        }
    } else {
        lines.push(Line::from(Span::styled(
            desc,
            Style::default().fg(theme::fg()),
        )));
    }

    let para = Paragraph::new(lines).wrap(Wrap { trim: false });
    frame.render_widget(para, inner);
}

fn render_empty_detail(frame: &mut Frame, area: Rect, focused: bool) {
    let block = active_block("", focused);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let lines = vec![
        Line::from(""),
        Line::from(Span::styled(
            "Select a table or view from the sidebar",
            Style::default().fg(theme::fg_dim()),
        )),
        Line::from(Span::styled(
            "to explore its schema and data.",
            Style::default().fg(theme::fg_dim()),
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled(" [/] ", Style::default().fg(theme::fg_muted())),
            Span::styled("to search", Style::default().fg(theme::fg_dim())),
            Span::styled("     [r] ", Style::default().fg(theme::fg_muted())),
            Span::styled("to refresh", Style::default().fg(theme::fg_dim())),
        ]),
    ];
    let para = Paragraph::new(lines).alignment(Alignment::Center);
    frame.render_widget(para, inner);
}

fn render_table_detail(app: &mut App, frame: &mut Frame, area: Rect) {
    let focused = app.explore.focus == ExplorePanel::Detail;

    let tab_idx: usize = match app.explore.right_tab {
        RightTab::Columns => 0,
        RightTab::Preview => 1,
        RightTab::Indexes => 2,
        RightTab::Ddl => 3,
        RightTab::Stats => 4,
    };

    // Determine item name, type suffix, and whether it's a view
    let (item_name, is_view, item_suffix) = match app.explore.selected_sidebar_item() {
        Some(SidebarItem::Table(idx)) => (
            app.explore
                .tables
                .get(*idx)
                .map_or("\u{2014}".to_string(), |t| t.name.clone()),
            false,
            None,
        ),
        Some(SidebarItem::View(idx)) => (
            app.explore
                .views
                .get(*idx)
                .map_or("\u{2014}".to_string(), |v| v.name.clone()),
            true,
            None,
        ),
        Some(SidebarItem::Trigger(idx)) => (
            app.explore
                .triggers
                .get(*idx)
                .cloned()
                .unwrap_or_else(|| "\u{2014}".to_string()),
            false,
            Some("  (trigger)"),
        ),
        _ => ("\u{2014}".to_string(), false, None),
    };

    let db_name = app
        .db
        .as_ref()
        .map(|db| db_filename(&db.path).to_string())
        .unwrap_or_else(|| "\u{2014}".to_string());

    // Preview reserves an extra row for the filter/sort indicator (2c).
    let show_filter_row = app.explore.right_tab == RightTab::Preview;
    let info_height = if show_filter_row { 5 } else { 4 };

    let outer =
        Layout::vertical([Constraint::Length(info_height), Constraint::Fill(1)]).split(area);

    // ── Info block ──────────────────────────────────────────────────────────
    // Title is the breadcrumb rendered as a styled Line
    let suffix_str = item_suffix.unwrap_or(if is_view { "  (view)" } else { "" });
    let breadcrumb_title = Line::from(vec![
        Span::raw(" "),
        Span::styled(db_name, Style::default().fg(theme::fg_dim())),
        Span::styled("  \u{203a}  ", Style::default().fg(theme::fg_mid())),
        Span::styled(
            item_name.clone(),
            Style::default()
                .fg(theme::accent_dim())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(suffix_str, Style::default().fg(theme::fg_dim())),
        Span::raw(" "),
    ]);
    let info_block = Block::bordered()
        .border_type(BorderType::Plain)
        .title(breadcrumb_title)
        .border_style(Style::default().fg(theme::border()));
    let info_inner = info_block.inner(outer[0]);
    frame.render_widget(info_block, outer[0]);

    // Content rows inside info block (2 fixed rows, +1 for Preview's filter/sort line)
    let info_row_count = if show_filter_row { 3 } else { 2 };
    let info_rows = Layout::vertical(vec![Constraint::Length(1); info_row_count]).split(info_inner);

    // Row 1: kind · columns · rows · indexes
    let col_count = app.explore.columns.len();
    let index_count = app
        .explore
        .table_stats
        .as_ref()
        .map(|s| s.index_names.len())
        .unwrap_or(0);
    let kind_label = if is_view { "VIEW" } else { "TABLE" };
    let dot = Span::styled("  \u{00b7}  ", Style::default().fg(theme::fg_dim()));
    let mut row1_spans = vec![
        Span::styled(
            format!(" {kind_label}"),
            Style::default()
                .fg(theme::fg())
                .add_modifier(Modifier::BOLD),
        ),
        dot.clone(),
        Span::styled(
            format!("{col_count} columns"),
            Style::default().fg(theme::fg_dim()),
        ),
        dot.clone(),
    ];
    row1_spans.extend(row_count_spans(
        app.explore.row_count,
        app.explore.row_count_exact,
    ));
    if !is_view {
        row1_spans.push(dot.clone());
        row1_spans.push(Span::styled(
            format!("{index_count} indexes"),
            Style::default().fg(theme::fg_dim()),
        ));
    }
    if app.readonly {
        row1_spans.push(dot);
        row1_spans.push(Span::styled(
            "read-only",
            Style::default().fg(theme::warn()),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(row1_spans)), info_rows[0]);

    // Row 2: storage stats (tables only; views show a note instead)
    if is_view {
        frame.render_widget(
            Paragraph::new(Span::styled(
                " View — no physical storage",
                Style::default().fg(theme::fg_muted()),
            )),
            info_rows[1],
        );
    } else if let Some(ref stats) = app.explore.table_stats {
        let analyzed_str = match stats.analyzed_rows {
            Some(n) => format!("{n} rows analyzed"),
            None => "not analyzed".to_string(),
        };

        match &stats.storage {
            Some(storage) => {
                let page_size: u64 = app
                    .explore
                    .pragmas
                    .iter()
                    .find(|p| p.name == "page_size")
                    .and_then(|p| p.value.parse().ok())
                    .unwrap_or(4096);
                let storage_bytes = storage.page_count * page_size;
                let storage_str = super::format_size(storage_bytes);

                let avg_row_str = match app.explore.row_count {
                    Some(rows) => match storage.payload_bytes.checked_div(rows) {
                        Some(avg) => format!("~{} / row", super::format_size(avg)),
                        None => "empty".to_string(), // rows == 0
                    },
                    None => "? / row".to_string(),
                };

                let frag_str = {
                    let total = storage.payload_bytes + storage.unused_bytes;
                    match (storage.unused_bytes * 100).checked_div(total) {
                        Some(pct) => format!("{pct}% unused"),
                        None => String::new(), // total == 0
                    }
                };

                let mut stat_parts: Vec<(&str, String)> = vec![
                    ("Pages:", format!("{}", storage.page_count)),
                    ("Storage:", storage_str),
                    ("Avg row:", avg_row_str),
                ];
                if !frag_str.is_empty() {
                    stat_parts.push(("", frag_str));
                }
                stat_parts.push(("", analyzed_str));

                let dot = Span::styled("  \u{00b7}  ", Style::default().fg(theme::fg_muted()));
                let mut spans: Vec<Span> = vec![Span::raw(" ")];
                for (i, (label, val)) in stat_parts.iter().enumerate() {
                    if i > 0 {
                        spans.push(dot.clone());
                    }
                    if !label.is_empty() {
                        spans.push(Span::styled(
                            format!("{label} "),
                            Style::default().fg(theme::fg_dim()),
                        ));
                    }
                    spans.push(Span::styled(val.clone(), Style::default().fg(theme::fg())));
                }
                frame.render_widget(Paragraph::new(Line::from(spans)), info_rows[1]);
            }
            None => {
                // (UX-G) The `dbstat` query failed (most commonly: the
                // vtable isn't compiled into this SQLite build) — say so
                // honestly rather than showing "Pages: 0 · 0 B" as if it
                // were a real, empty-table measurement. `analyzed_rows`
                // doesn't depend on dbstat, so it's still shown alongside.
                let dot = Span::styled("  \u{00b7}  ", Style::default().fg(theme::fg_muted()));
                let spans = vec![
                    Span::raw(" "),
                    Span::styled(
                        "storage stats unavailable",
                        Style::default().fg(theme::fg_muted()),
                    ),
                    dot,
                    Span::styled(analyzed_str, Style::default().fg(theme::fg())),
                ];
                frame.render_widget(Paragraph::new(Line::from(spans)), info_rows[1]);
            }
        }
    } else {
        frame.render_widget(
            Paragraph::new(Span::styled(
                " Loading stats\u{2026}",
                Style::default().fg(theme::fg_muted()),
            )),
            info_rows[1],
        );
    }

    // Row 3 (Preview only): filter input while editing, or a summary of the
    // active filter/sort (2c/2d) so the user can see *why* the preview is
    // filtered.
    if show_filter_row {
        render_preview_filter_line(app, frame, info_rows[2]);
    }

    // ── Details block ───────────────────────────────────────────────────────
    let details_block = active_block("Details", focused);
    let details_inner = details_block.inner(outer[1]);
    frame.render_widget(details_block, outer[1]);

    if details_inner.height < 3 {
        return;
    }

    // A trigger only ever has DDL to show (B6, `right_tab` is forced to
    // `Ddl` whenever one is selected) — the 5-tab bar would advertise tabs
    // that don't apply, so it's skipped entirely and DDL gets the space back.
    let is_trigger = matches!(
        app.explore.selected_sidebar_item(),
        Some(SidebarItem::Trigger(_))
    );

    if is_trigger {
        let details_layout = Layout::vertical([
            Constraint::Length(1), // top padding
            Constraint::Fill(1),   // content (DDL only)
        ])
        .split(details_inner);
        let content_area = Rect {
            x: details_layout[1].x + 1,
            width: details_layout[1].width.saturating_sub(1),
            ..details_layout[1]
        };
        render_ddl_content(app, frame, content_area);
        return;
    }

    // Inner layout: padding(1) + tab_bar(1) + separator(1) + content(Fill)
    let details_layout = Layout::vertical([
        Constraint::Length(1), // top padding
        Constraint::Length(1), // tab bar
        Constraint::Length(1), // separator
        Constraint::Fill(1),   // content
    ])
    .split(details_inner);

    // Tab bar
    let active_style = Style::default()
        .bg(theme::tab_active_bg())
        .fg(theme::tab_active_fg())
        .add_modifier(Modifier::BOLD);
    let inactive_style = Style::default().fg(theme::fg_dim());
    let tab_style = |idx: usize| {
        if focused && tab_idx == idx {
            active_style
        } else {
            inactive_style
        }
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" Columns  ", tab_style(0)),
            Span::styled("  Preview  ", tab_style(1)),
            Span::styled("  Indexes  ", tab_style(2)),
            Span::styled("  DDL  ", tab_style(3)),
            Span::styled("  Stats  ", tab_style(4)),
        ])),
        details_layout[1],
    );

    // Separator line
    let sep = "\u{2500}".repeat(details_inner.width as usize);
    frame.render_widget(
        Paragraph::new(Span::styled(sep, Style::default().fg(theme::border()))),
        details_layout[2],
    );

    // Content — inset 1 column on the left to match the info block's margin
    let content_area = Rect {
        x: details_layout[3].x + 1,
        width: details_layout[3].width.saturating_sub(1),
        ..details_layout[3]
    };
    match app.explore.right_tab {
        RightTab::Columns => render_columns_content(app, frame, content_area),
        RightTab::Preview => render_preview_content(app, frame, content_area),
        RightTab::Indexes => render_indexes_content(app, frame, content_area),
        RightTab::Ddl => render_ddl_content(app, frame, content_area),
        RightTab::Stats => render_stats_content(app, frame, content_area),
    }
}

fn render_columns_content(app: &mut App, frame: &mut Frame, area: Rect) {
    if app.explore.columns.is_empty() {
        frame.render_widget(
            Paragraph::new("No columns")
                .style(Style::default().fg(theme::fg_dim()))
                .alignment(Alignment::Center),
            area,
        );
        return;
    }

    let header = Row::new(["NAME", "TYPE", "NN", "PK", "DEFAULT", "FK"])
        .style(
            Style::default()
                .fg(theme::accent_dim())
                .add_modifier(Modifier::BOLD),
        )
        .height(1);

    // Build a lookup: column name → FK reference string
    let fk_map: std::collections::HashMap<String, String> = app
        .explore
        .foreign_keys
        .iter()
        .map(|fk: &ForeignKey| {
            let label = format!("\u{2192} {}({})", fk.to_table, fk.to_column);
            (fk.from_column.clone(), label)
        })
        .collect();

    let rows: Vec<Row> = app
        .explore
        .columns
        .iter()
        .map(|c| {
            let fk_text = fk_map.get(&c.name).cloned().unwrap_or_default();
            // (table_xinfo) A dim marker distinguishes generated/hidden
            // columns from ordinary ones — everything else about them
            // (autocomplete, filters, stats) works unchanged, so this is
            // purely informational.
            let type_cell = match c.kind {
                ColumnKind::Normal => {
                    Cell::from(c.col_type.clone()).style(Style::default().fg(theme::col_type()))
                }
                other => {
                    let marker = match other {
                        ColumnKind::GeneratedVirtual => " \u{00b7}gen(v)",
                        ColumnKind::GeneratedStored => " \u{00b7}gen(s)",
                        ColumnKind::Hidden => " \u{00b7}hidden",
                        ColumnKind::Normal => unreachable!(),
                    };
                    Cell::from(Line::from(vec![
                        Span::styled(c.col_type.clone(), Style::default().fg(theme::col_type())),
                        Span::styled(marker, Style::default().fg(theme::fg_dim())),
                    ]))
                }
            };
            Row::new([
                Cell::from(c.name.clone()).style(Style::default().add_modifier(Modifier::BOLD)),
                type_cell,
                Cell::from(if c.not_null { "\u{2713}" } else { "\u{00b7}" }).style(
                    Style::default().fg(if c.not_null {
                        theme::ok()
                    } else {
                        theme::fg_muted()
                    }),
                ),
                Cell::from(if c.primary_key {
                    "\u{2713}"
                } else {
                    "\u{00b7}"
                })
                .style(Style::default().fg(if c.primary_key {
                    theme::accent_dim()
                } else {
                    theme::fg_muted()
                })),
                Cell::from(c.default_value.as_deref().unwrap_or("").to_string())
                    .style(Style::default().fg(theme::fg_dim())),
                Cell::from(fk_text).style(Style::default().fg(theme::warn())),
            ])
        })
        .collect();

    let widths = [
        Constraint::Fill(3),
        Constraint::Fill(2),
        Constraint::Length(4),
        Constraint::Length(4),
        Constraint::Fill(2),
        Constraint::Fill(2),
    ];

    let table = Table::new(rows, widths)
        .header(header)
        .row_highlight_style(highlight_style())
        .column_spacing(1);

    frame.render_stateful_widget(table, area, &mut app.explore.col_state);
}

fn render_indexes_content(app: &mut App, frame: &mut Frame, area: Rect) {
    if app.explore.indexes.is_empty() {
        let msg = if app.explore.indexes_loaded {
            "No indexes on this table"
        } else {
            "Loading\u{2026}"
        };
        frame.render_widget(
            Paragraph::new(msg)
                .style(Style::default().fg(theme::fg_dim()))
                .alignment(Alignment::Center),
            area,
        );
        return;
    }

    let header = Row::new(["NAME", "COLUMNS", "UNIQUE", "PARTIAL", "SQL"])
        .style(
            Style::default()
                .fg(theme::accent_dim())
                .add_modifier(Modifier::BOLD),
        )
        .height(1);

    let rows: Vec<Row> = app
        .explore
        .indexes
        .iter()
        .map(|idx| {
            let cols_str = idx.columns.join(", ");
            let unique_str = if idx.unique { "\u{2713}" } else { "\u{00b7}" };
            let partial_str = if idx.partial { "\u{2713}" } else { "\u{00b7}" };
            let sql_str = idx.sql.as_deref().unwrap_or("").to_string();
            Row::new([
                Cell::from(idx.name.clone()).style(Style::default().add_modifier(Modifier::BOLD)),
                Cell::from(cols_str).style(Style::default().fg(theme::fg())),
                Cell::from(unique_str).style(Style::default().fg(if idx.unique {
                    theme::ok()
                } else {
                    theme::fg_muted()
                })),
                Cell::from(partial_str).style(Style::default().fg(if idx.partial {
                    theme::warn()
                } else {
                    theme::fg_muted()
                })),
                Cell::from(sql_str).style(Style::default().fg(theme::fg_dim())),
            ])
        })
        .collect();

    let widths = [
        Constraint::Fill(3),
        Constraint::Fill(3),
        Constraint::Length(7),
        Constraint::Length(8),
        Constraint::Fill(5),
    ];

    let table = Table::new(rows, widths)
        .header(header)
        .row_highlight_style(highlight_style())
        .column_spacing(1);

    frame.render_widget(table, area);
}

fn render_ddl_content(app: &mut App, frame: &mut Frame, area: Rect) {
    let text = match &app.explore.ddl {
        Some(sql) if !sql.is_empty() => sql.clone(),
        _ => {
            if app.explore.ddl_loaded {
                "(no DDL available)".to_string()
            } else {
                "Loading\u{2026}".to_string()
            }
        }
    };
    let para = Paragraph::new(text)
        .style(Style::default().fg(theme::fg()))
        .wrap(Wrap { trim: false });
    frame.render_widget(para, area);
}

fn render_stats_content(app: &mut App, frame: &mut Frame, area: Rect) {
    if !app.explore.column_stats_loaded {
        let lines = vec![
            Line::from(""),
            Line::from(Span::styled(
                "Press [s] to compute column statistics",
                Style::default().fg(theme::fg_dim()),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "This runs COUNT(DISTINCT), NULL count, MIN and MAX for each column.",
                Style::default().fg(theme::fg_muted()),
            )),
        ];
        frame.render_widget(Paragraph::new(lines).alignment(Alignment::Center), area);
        return;
    }

    // Timing line at the top
    let timing_area = Rect { height: 1, ..area };
    let content_area = Rect {
        y: area.y + 1,
        height: area.height.saturating_sub(1),
        ..area
    };

    if let Some(ref t) = app.explore.column_stats_time {
        frame.render_widget(
            Paragraph::new(Span::styled(
                format!("Computed in {t}"),
                Style::default().fg(theme::fg_muted()),
            )),
            timing_area,
        );
    }

    if app.explore.column_stats.is_empty() {
        frame.render_widget(
            Paragraph::new("No columns to analyze")
                .style(Style::default().fg(theme::fg_dim()))
                .alignment(Alignment::Center),
            content_area,
        );
        return;
    }

    let header = Row::new(["COLUMN", "DISTINCT", "NULLS", "NULL%", "MIN", "MAX"])
        .style(
            Style::default()
                .fg(theme::accent_dim())
                .add_modifier(Modifier::BOLD),
        )
        .height(1);

    let rows: Vec<Row> = app
        .explore
        .column_stats
        .iter()
        .map(|cs| {
            Row::new([
                Cell::from(cs.column.clone()).style(Style::default().add_modifier(Modifier::BOLD)),
                Cell::from(cs.distinct_count.to_string()).style(Style::default().fg(theme::fg())),
                Cell::from(cs.null_count.to_string()).style(Style::default().fg(
                    if cs.null_count > 0 {
                        theme::warn()
                    } else {
                        theme::fg_dim()
                    },
                )),
                Cell::from(format!("{:.1}%", cs.null_pct)).style(Style::default().fg(
                    if cs.null_pct > 0.0 {
                        theme::warn()
                    } else {
                        theme::fg_dim()
                    },
                )),
                Cell::from(cs.min_value.as_deref().unwrap_or("\u{2014}").to_string())
                    .style(Style::default().fg(theme::fg_dim())),
                Cell::from(cs.max_value.as_deref().unwrap_or("\u{2014}").to_string())
                    .style(Style::default().fg(theme::fg_dim())),
            ])
        })
        .collect();

    let widths = [
        Constraint::Fill(3),
        Constraint::Fill(2),
        Constraint::Fill(2),
        Constraint::Length(7),
        Constraint::Fill(3),
        Constraint::Fill(3),
    ];

    let table = Table::new(rows, widths)
        .header(header)
        .row_highlight_style(highlight_style())
        .column_spacing(1);

    frame.render_widget(table, content_area);
}

/// Renders the info-strip line reserved for Preview: the filter input while
/// editing, otherwise a summary of the active filter/sort (2c/2d) so the user
/// can see *why* the preview is filtered, or a bare hint when neither is set.
fn render_preview_filter_line(app: &App, frame: &mut Frame, area: Rect) {
    if app.explore.preview_filter_editing {
        let line = Line::from(vec![
            Span::styled("  Filter: ", Style::default().fg(theme::fg_dim())),
            Span::styled(
                format!("{}\u{2588}", app.explore.preview_filter_buf),
                Style::default().fg(theme::fg()),
            ),
        ]);
        frame.render_widget(Paragraph::new(line), area);
        return;
    }

    let mut spans: Vec<Span> = vec![];
    match &app.explore.preview_filter {
        PreviewFilter::None => {}
        PreviewFilter::Contains(s) => {
            spans.push(Span::styled(
                "  Filter: ",
                Style::default().fg(theme::fg_dim()),
            ));
            spans.push(Span::styled(
                format!("\"{s}\""),
                Style::default().fg(theme::accent()),
            ));
        }
        PreviewFilter::Eq { column, value } => {
            spans.push(Span::styled(
                "  FK filter: ",
                Style::default().fg(theme::fg_dim()),
            ));
            spans.push(Span::styled(
                format!("{column} = {value}"),
                Style::default().fg(theme::accent()),
            ));
        }
    }
    if let Some((col, dir)) = &app.explore.preview_sort {
        spans.push(Span::styled(
            if spans.is_empty() {
                "  "
            } else {
                "  \u{00b7}  "
            },
            Style::default().fg(theme::fg_muted()),
        ));
        spans.push(Span::styled("Sort: ", Style::default().fg(theme::fg_dim())));
        spans.push(Span::styled(
            format!("{col} {}", dir.arrow()),
            Style::default().fg(theme::accent()),
        ));
    }
    if spans.is_empty() {
        spans.push(Span::styled(
            "  f: filter  \u{00b7}  o: sort",
            Style::default().fg(theme::fg_muted()),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_preview_content(app: &mut App, frame: &mut Frame, area: Rect) {
    // (B2) A preview load failure (e.g. a view referencing a dropped table)
    // is shown as an error, not the misleading "Empty table" message — same
    // error style as Query > Results.
    if let Some(err) = &app.explore.preview_error {
        let err_text = Text::from(err.as_str()).style(Style::default().fg(theme::err()));
        frame.render_widget(Paragraph::new(err_text).wrap(Wrap { trim: false }), area);
        return;
    }

    let preview = match &app.explore.preview {
        Some(p) => p,
        None => {
            frame.render_widget(
                Paragraph::new("Loading preview\u{2026}")
                    .style(Style::default().fg(theme::fg_dim())),
                area,
            );
            return;
        }
    };

    if preview.rows.is_empty() && preview.columns.is_empty() {
        frame.render_widget(
            Paragraph::new("Empty table")
                .style(Style::default().fg(theme::fg_dim()))
                .alignment(Alignment::Center),
            area,
        );
        return;
    }

    // Reserve a dim, right-aligned row-number gutter as the first column (2a)
    // — Preview's row numbers are always plain 1-based (no page offset).
    let gutter_width = (preview.rows.len().max(1).to_string().len() as u16) + 1;
    let grid_width = area.width.saturating_sub(gutter_width + 1);

    // Memoized (6b) — see the matching comment in
    // ui/query.rs::render_results.
    let (mut visible_cols, mut widths) = cached_column_widths(
        &mut app.explore.preview_width_cache,
        app.explore.preview_gen,
        grid_width,
        app.explore.preview_x,
        &preview.columns,
        &preview.rows,
        100,
    );

    // Keep the cell cursor in view (2a) — see the matching comment in
    // ui/query.rs::render_results for why this lives in render, not the
    // event handler.
    let sel_col = app
        .explore
        .preview_sel_col
        .min(preview.columns.len().saturating_sub(1));
    if !visible_cols.iter().any(|(ci, _)| *ci == sel_col) {
        app.explore.preview_x = sel_col;
        (visible_cols, widths) = cached_column_widths(
            &mut app.explore.preview_width_cache,
            app.explore.preview_gen,
            grid_width,
            sel_col,
            &preview.columns,
            &preview.rows,
            100,
        );
    }

    let mut full_widths = vec![Constraint::Length(gutter_width)];
    full_widths.extend(widths);

    // (UX-E) Hidden-column indicators: when panning has columns off-screen
    // in either direction, mark the first/last *visible* data column's
    // header with a `◂`/`▸` glyph — applied to the header text only, after
    // the width cache above (a marker-widened header may render very
    // slightly truncated, which is acceptable).
    let show_left_indicator = visible_cols.first().is_some_and(|(ci, _)| *ci > 0);
    let show_right_indicator = visible_cols
        .last()
        .is_some_and(|(ci, _)| *ci < preview.columns.len().saturating_sub(1));
    let last_visible = visible_cols.len().saturating_sub(1);

    let header_cells: Vec<Cell> = std::iter::once(Cell::from(""))
        .chain(visible_cols.iter().enumerate().map(|(vis_i, (ci, name))| {
            let sort_suffix = match &app.explore.preview_sort {
                Some((c, dir)) if c == name => format!(" {}", dir.arrow()),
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

    let selected_row = app.explore.preview_state.selected();
    let gutter_num_width = (gutter_width as usize).saturating_sub(1);
    let rows: Vec<Row> = preview
        .rows
        .iter()
        .enumerate()
        .map(|(row_idx, row)| {
            let is_row_selected = selected_row == Some(row_idx);
            let gutter_cell = Cell::from(format!("{:>gutter_num_width$}", row_idx + 1))
                .style(Style::default().fg(theme::fg_dim()));
            let data_cells = visible_cols.iter().map(|(ci, _)| {
                let cell = row.get(*ci);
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
        .column_spacing(1);

    frame.render_stateful_widget(table, area, &mut app.explore.preview_state);
}
