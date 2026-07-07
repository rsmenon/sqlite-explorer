use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, List, ListItem, ListState, Paragraph},
};

use crate::app::{App, Focus};
use crate::theme::{self, ThemePreference};

use super::{db_filename, format_size, highlight_style, render_hint_bar};

pub fn render_settings(app: &App, frame: &mut Frame, area: Rect) {
    let show_warning = app
        .version_info
        .as_ref()
        .is_some_and(|v| v.newer_than_bundled);
    let recents_len = app.settings.recents.len();
    let recents_height: u16 = if recents_len == 0 {
        3
    } else {
        (recents_len as u16 + 2).min(8)
    };

    let mut constraints = vec![
        Constraint::Length(5),              // connection block
        Constraint::Length(recents_height), // recent databases
        Constraint::Length(11),             // db info block (blank + 8 rows + borders)
    ];
    if show_warning {
        constraints.push(Constraint::Length(6)); // compatibility warning
    }
    constraints.push(Constraint::Fill(1));
    constraints.push(Constraint::Length(1)); // hint bar

    let layout = Layout::vertical(constraints).split(area.inner(Margin {
        horizontal: 2,
        vertical: 1,
    }));

    let conn_area = layout[0];
    let recents_area = layout[1];
    let info_area = layout[2];
    let warn_area = if show_warning { Some(layout[3]) } else { None };
    let hint_area = layout[layout.len() - 1];

    let focused = app.focus == Focus::ModeContent;

    render_connection_block(app, frame, conn_area);
    render_recents_block(app, frame, recents_area);
    render_db_info_block(app, frame, info_area);
    if let Some(warn_area) = warn_area {
        render_compat_warning(app, frame, warn_area);
    }
    render_hint_bar(frame, hint_area, &settings_hints(app), focused);
}

fn settings_hints(app: &App) -> Vec<(&'static str, &'static str)> {
    if app.settings.editing {
        vec![
            ("Enter", "Confirm"),
            ("Esc", "Cancel"),
            ("Tab", "Complete path"),
            ("Home/End", "Start/End"),
        ]
    } else {
        let mut hints = vec![
            ("e", "Edit path"),
            ("t", "Theme"),
            ("j/k", "Recents"),
            ("Enter", "Open"),
        ];
        // (UX-F) Only advertised when there's something to delete.
        if !app.settings.recents.is_empty() {
            hints.push(("d", "Delete recent"));
        }
        hints.push(("+/-", "Page size"));
        hints.push(("Esc", "Tabs"));
        hints
    }
}

fn render_connection_block(app: &App, frame: &mut Frame, area: Rect) {
    let conn_block = Block::bordered()
        .border_type(BorderType::Plain)
        .border_style(Style::default().fg(theme::border()))
        .title(" Connection ")
        .title_style(Style::default().fg(theme::accent_dim()));

    let inner = conn_block.inner(area);
    frame.render_widget(conn_block, area);

    let conn_rows = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .split(inner);

    let mut label_spans = vec![Span::styled(
        "  Database path: ",
        Style::default().fg(theme::fg_dim()),
    )];
    if app.readonly {
        label_spans.push(Span::styled(
            "read-only",
            Style::default().fg(theme::warn()),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(label_spans)), conn_rows[0]);

    frame.render_widget(path_field_line(app), conn_rows[1]);

    if let Some(ref err) = app.settings.error {
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::raw("  "),
                Span::styled(err, Style::default().fg(theme::err())),
            ])),
            conn_rows[2],
        );
    }
}

/// Builds the path-field line, including a visible block cursor at
/// `app.settings.cursor` while editing.
fn path_field_line(app: &App) -> Paragraph<'static> {
    let input = &app.settings.input;

    if !app.settings.editing {
        let text = if input.is_empty() {
            "<no file>".to_string()
        } else {
            input.clone()
        };
        let style = if input.is_empty() {
            Style::default().fg(theme::fg_dim())
        } else {
            Style::default().fg(theme::fg())
        };
        return Paragraph::new(Line::from(vec![Span::raw("  "), Span::styled(text, style)]));
    }

    let chars: Vec<char> = input.chars().collect();
    let cursor = app.settings.cursor.min(chars.len());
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

    Paragraph::new(Line::from(vec![
        Span::raw("  "),
        Span::styled(before, Style::default().fg(theme::fg())),
        // Reverse video (5): reads as a solid cursor block in both light
        // and dark terminals without a dedicated ANSI color.
        Span::styled(at, Style::default().add_modifier(Modifier::REVERSED)),
        Span::styled(after, Style::default().fg(theme::fg())),
    ]))
}

fn render_recents_block(app: &App, frame: &mut Frame, area: Rect) {
    let recents = &app.settings.recents;
    let title = if recents.is_empty() {
        " Recent ".to_string()
    } else {
        format!(" Recent ({}) ", recents.len())
    };
    let block = Block::bordered()
        .border_type(BorderType::Plain)
        .border_style(Style::default().fg(theme::border()))
        .title(title)
        .title_style(Style::default().fg(theme::accent_dim()));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if recents.is_empty() {
        frame.render_widget(
            Paragraph::new(" No recent databases").style(Style::default().fg(theme::fg_dim())),
            inner,
        );
        return;
    }

    let items: Vec<ListItem> = recents
        .iter()
        .map(|r| {
            let date = r.last_opened_at.chars().take(10).collect::<String>();
            // (UX-F) Flag entries whose file no longer exists on disk — a
            // stat per visible recent (at most 15) is cheap, and redraws are
            // event-driven (6a), not per-frame.
            let missing = !std::path::Path::new(&r.path).exists();
            let path_text = if missing {
                format!("  {} (missing)", r.path)
            } else {
                format!("  {}", r.path)
            };
            let path_style = if missing {
                Style::default().fg(theme::fg_muted())
            } else {
                Style::default().fg(theme::fg_dim())
            };
            ListItem::new(Line::from(vec![
                Span::styled(
                    format!("  {}", db_filename(&r.path)),
                    Style::default().fg(theme::fg()),
                ),
                Span::styled(path_text, path_style),
                Span::styled(format!("  {date}"), Style::default().fg(theme::fg_muted())),
            ]))
        })
        .collect();

    let list = List::new(items).highlight_style(highlight_style());
    let mut list_state = ListState::default();
    list_state.select(Some(app.settings.recents_selected.min(recents.len() - 1)));
    frame.render_stateful_widget(list, inner, &mut list_state);
}

fn render_db_info_block(app: &App, frame: &mut Frame, area: Rect) {
    let info_block = Block::bordered()
        .border_type(BorderType::Plain)
        .border_style(Style::default().fg(theme::border()))
        .title(" Database Info ")
        .title_style(Style::default().fg(theme::accent_dim()));
    let inner2 = info_block.inner(area);
    frame.render_widget(info_block, area);

    let info_rows = Layout::vertical([Constraint::Length(1); 9]).split(inner2);

    let (tables, views, size, path_disp) = match &app.db {
        None => (
            "—".to_string(),
            "—".to_string(),
            "—".to_string(),
            "no file open".to_string(),
        ),
        Some(db) => (
            app.cached_table_count.to_string(),
            app.cached_view_count.to_string(),
            db.file_size().map_or("?".to_string(), format_size),
            db.path.clone(),
        ),
    };

    let sqlite_ver = app
        .version_info
        .as_ref()
        .map(|v| v.library_version.as_str())
        .unwrap_or("—");
    let db_written_by = app
        .version_info
        .as_ref()
        .and_then(|v| v.db_written_version.as_deref())
        .unwrap_or("unknown");
    let page_size = app.query.page_size.to_string();
    // "auto (dark)"/"auto (light)" when following the terminal's own
    // detected background; a bare "dark"/"light" when explicitly overridden.
    let theme_display = match app.theme_preference {
        ThemePreference::Auto => format!("auto ({})", app.theme.as_str()),
        ThemePreference::Dark => "dark".to_string(),
        ThemePreference::Light => "light".to_string(),
    };

    let info_items: &[(&str, &str)] = &[
        ("Path", path_disp.as_str()),
        ("Tables", tables.as_str()),
        ("Views", views.as_str()),
        ("File size", size.as_str()),
        ("Page size (results)", page_size.as_str()),
        ("SQLite (sqex)", sqlite_ver),
        ("DB written by", db_written_by),
        ("Theme", theme_display.as_str()),
    ];
    for (i, (label, val)) in info_items.iter().enumerate() {
        if i + 1 < info_rows.len() {
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(format!("  {label}: "), Style::default().fg(theme::fg_dim())),
                    Span::styled(*val, Style::default().fg(theme::fg())),
                ])),
                info_rows[i + 1],
            );
        }
    }
}

fn render_compat_warning(app: &App, frame: &mut Frame, area: Rect) {
    let lib_ver = app
        .version_info
        .as_ref()
        .map(|v| v.library_version.as_str())
        .unwrap_or("?");
    let db_ver = app
        .version_info
        .as_ref()
        .and_then(|v| v.db_written_version.as_deref())
        .unwrap_or("?");

    let warn_block = Block::bordered()
        .border_type(BorderType::Plain)
        .border_style(Style::default().fg(theme::warn()))
        .title(" Compatibility Warning ")
        .title_style(Style::default().fg(theme::accent_dim()));
    let warn_inner = warn_block.inner(area);
    frame.render_widget(warn_block, area);

    let warn_text = format!(
        "This database was last modified by SQLite {db_ver}, which is newer \
         than the bundled version ({lib_ver}). Some features may not be fully supported."
    );
    frame.render_widget(
        Paragraph::new(warn_text)
            .style(Style::default().fg(theme::warn()))
            .wrap(ratatui::widgets::Wrap { trim: true }),
        warn_inner,
    );
}
