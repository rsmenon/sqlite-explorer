use crossterm::event::{KeyCode, KeyEvent};

use crate::store::RecentDb;
use crate::theme::{self, ThemePreference};

use super::{App, char_byte_offset};

/// Page-size options cycled by `+`/`-` in Settings.
pub const PAGE_SIZES: [usize; 4] = [100, 200, 500, 1000];

/// Step `current` one entry forward (`forward = true`) or backward through
/// `PAGE_SIZES`, clamping at the ends.
pub fn cycle_page_size(current: usize, forward: bool) -> usize {
    let idx = PAGE_SIZES
        .iter()
        .position(|&x| x == current)
        .unwrap_or(1 /* default: 200 */);
    let new_idx = if forward {
        (idx + 1).min(PAGE_SIZES.len() - 1)
    } else {
        idx.saturating_sub(1)
    };
    PAGE_SIZES[new_idx]
}

// ─── SettingsState ────────────────────────────────────────────────────────────

pub struct SettingsState {
    pub input: String,
    pub error: Option<String>,
    /// True while the path field is being edited (captures most keys).
    pub editing: bool,
    /// Char index (not byte index) of the edit cursor within `input`.
    pub cursor: usize,
    /// `input`'s value from just before editing started — restored on Esc.
    edit_backup: Option<String>,
    /// Cached recent-databases list (loaded at startup and refreshed after
    /// every successful open — never queried per-frame from the render path).
    pub recents: Vec<RecentDb>,
    pub recents_selected: usize,
}

impl SettingsState {
    pub fn new(path: &str) -> Self {
        Self {
            input: path.to_string(),
            error: None,
            editing: false,
            cursor: 0,
            edit_backup: None,
            recents: vec![],
            recents_selected: 0,
        }
    }
}

// ─── App::handle_settings ─────────────────────────────────────────────────────

impl App {
    pub fn handle_settings(&mut self, key: KeyEvent) -> bool {
        if self.settings.editing {
            return self.handle_settings_editing(key);
        }

        match key.code {
            // `e` or Enter starts editing — except Enter with a non-empty
            // recents list opens the currently-selected recent instead
            // (matches the "Recent" list's own Enter-to-open contract; `e`
            // remains the unambiguous "edit the path" shortcut either way).
            KeyCode::Enter if !self.settings.recents.is_empty() => {
                self.open_selected_recent();
                true
            }
            KeyCode::Char('e') | KeyCode::Enter => {
                self.start_editing_path();
                true
            }
            KeyCode::Char('t') => {
                self.theme_preference = self.theme_preference.cycle();
                self.theme = self.theme_preference.resolve(self.detected_theme);
                theme::set_theme(self.theme);
                if let Some(store) = &self.store {
                    let _ = store.set_setting("theme", self.theme_preference.as_str());
                }
                let msg = match self.theme_preference {
                    ThemePreference::Auto => format!("Theme: auto ({})", self.theme.as_str()),
                    ThemePreference::Dark => "Theme: dark".to_string(),
                    ThemePreference::Light => "Theme: light".to_string(),
                };
                self.set_status(msg);
                true
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let len = self.settings.recents.len();
                if len > 0 && self.settings.recents_selected + 1 < len {
                    self.settings.recents_selected += 1;
                }
                true
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.settings.recents_selected = self.settings.recents_selected.saturating_sub(1);
                true
            }
            KeyCode::Char('d') if !self.settings.recents.is_empty() => {
                self.delete_selected_recent();
                true
            }
            KeyCode::Char('+') | KeyCode::Char('=') => {
                self.set_page_size(cycle_page_size(self.query.page_size, true));
                true
            }
            KeyCode::Char('-') => {
                self.set_page_size(cycle_page_size(self.query.page_size, false));
                true
            }
            KeyCode::Esc => false, // bubble to TopBar
            _ => false,
        }
    }

    fn handle_settings_editing(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Esc => {
                if let Some(backup) = self.settings.edit_backup.take() {
                    self.settings.input = backup;
                }
                self.settings.editing = false;
            }
            KeyCode::Enter => {
                self.settings.edit_backup = None;
                self.settings.editing = false;
                let path = self.settings.input.clone();
                self.open_db(&path);
            }
            // Tab is handled by the global handler in `App::handle_event`
            // (guarded the same way as Explore search-mode) before it ever
            // reaches here — never routed to this match.
            KeyCode::Backspace => {
                if self.settings.cursor > 0 {
                    let del_idx = self.settings.cursor - 1;
                    let byte_idx = char_byte_offset(&self.settings.input, del_idx);
                    self.settings.input.remove(byte_idx);
                    self.settings.cursor -= 1;
                }
            }
            KeyCode::Left => {
                self.settings.cursor = self.settings.cursor.saturating_sub(1);
            }
            KeyCode::Right => {
                let len = self.settings.input.chars().count();
                self.settings.cursor = (self.settings.cursor + 1).min(len);
            }
            KeyCode::Home => {
                self.settings.cursor = 0;
            }
            KeyCode::End => {
                self.settings.cursor = self.settings.input.chars().count();
            }
            KeyCode::Char(c) => {
                let byte_idx = char_byte_offset(&self.settings.input, self.settings.cursor);
                self.settings.input.insert(byte_idx, c);
                self.settings.cursor += 1;
            }
            _ => {}
        }
        true // editing mode swallows everything
    }

    fn start_editing_path(&mut self) {
        self.settings.edit_backup = Some(self.settings.input.clone());
        self.settings.editing = true;
        self.settings.cursor = self.settings.input.chars().count();
    }

    fn open_selected_recent(&mut self) {
        if let Some(entry) = self.settings.recents.get(self.settings.recents_selected) {
            let path = entry.path.clone();
            self.open_db(&path);
        }
    }

    /// `d` in Settings (recents non-empty, UX-F): delete the selected recent
    /// database entry — no confirmation (a low-stakes, easily-repeated
    /// action: the entry is just a shortcut, not the database file itself).
    /// Refreshes the cached recents list afterward (`App::refresh_recents`
    /// also clamps the selection if the deleted entry was last).
    fn delete_selected_recent(&mut self) {
        let Some(entry) = self.settings.recents.get(self.settings.recents_selected) else {
            return;
        };
        let path = entry.path.clone();
        let Some(store) = &self.store else {
            self.set_status("Store unavailable");
            return;
        };
        match store.delete_recent(&path) {
            Ok(()) => {
                self.refresh_recents();
                self.set_status(format!("Removed {path} from recents"));
            }
            Err(e) => self.set_status(format!("Failed to remove recent: {e}")),
        }
    }

    fn set_page_size(&mut self, size: usize) {
        self.query.page_size = size;
        if let Some(store) = &self.store {
            let _ = store.set_setting("page_size", &size.to_string());
        }
    }

    /// Tab-completion for the path field: matches filenames in the parent
    /// directory against the typed fragment and extends the input to their
    /// longest common prefix.
    pub fn complete_settings_path(&mut self) {
        let input = self.settings.input.clone();
        let (dir, prefix) = split_dir_and_prefix(&input);
        let search_dir = if dir.is_empty() {
            ".".to_string()
        } else {
            dir.clone()
        };

        let entries = match std::fs::read_dir(&search_dir) {
            Ok(rd) => rd,
            Err(_) => return,
        };
        let mut matches: Vec<String> = entries
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|name| name.starts_with(&prefix))
            .collect();
        if matches.is_empty() {
            return;
        }
        matches.sort();

        let common = longest_common_prefix(&matches);
        if common.chars().count() <= prefix.chars().count() {
            return;
        }

        let mut new_input = format!("{dir}{common}");
        if matches.len() == 1 && std::path::Path::new(&new_input).is_dir() {
            new_input.push('/');
        }
        self.settings.cursor = new_input.chars().count();
        self.settings.input = new_input;
    }
}

/// Split a path-in-progress into its directory portion (with a trailing `/`,
/// or empty for a bare relative fragment) and the filename fragment typed so
/// far, for tab-completion purposes.
fn split_dir_and_prefix(input: &str) -> (String, String) {
    if input.is_empty() || input.ends_with('/') {
        return (input.to_string(), String::new());
    }
    let path = std::path::Path::new(input);
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => (
            format!("{}/", parent.display()),
            name.to_string_lossy().to_string(),
        ),
        _ => (String::new(), input.to_string()),
    }
}

/// Longest common prefix (char-safe) shared by every string in `items`.
/// Returns an empty string if `items` is empty.
fn longest_common_prefix(items: &[String]) -> String {
    let mut iter = items.iter();
    let first = match iter.next() {
        Some(s) => s,
        None => return String::new(),
    };
    let mut prefix_len = first.chars().count();
    for item in iter {
        let shared = first
            .chars()
            .zip(item.chars())
            .take_while(|(a, b)| a == b)
            .count();
        prefix_len = prefix_len.min(shared);
    }
    first.chars().take(prefix_len).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_size_cycles_forward_and_backward() {
        assert_eq!(cycle_page_size(200, true), 500);
        assert_eq!(cycle_page_size(1000, true), 1000); // clamped at top
        assert_eq!(cycle_page_size(200, false), 100);
        assert_eq!(cycle_page_size(100, false), 100); // clamped at bottom
    }

    #[test]
    fn page_size_unknown_current_falls_back_near_default() {
        // Defensive: an out-of-band value shouldn't panic — treated as if at
        // the default (200) slot.
        assert_eq!(cycle_page_size(42, true), 500);
    }

    #[test]
    fn longest_common_prefix_across_matches() {
        let items = vec!["report_jan.db".to_string(), "report_feb.db".to_string()];
        assert_eq!(longest_common_prefix(&items), "report_");
    }

    #[test]
    fn longest_common_prefix_single_item_is_itself() {
        let items = vec!["only.db".to_string()];
        assert_eq!(longest_common_prefix(&items), "only.db");
    }

    #[test]
    fn split_dir_and_prefix_handles_bare_and_nested_paths() {
        assert_eq!(
            split_dir_and_prefix("data.db"),
            (String::new(), "data.db".to_string())
        );
        assert_eq!(
            split_dir_and_prefix("/tmp/da"),
            ("/tmp/".to_string(), "da".to_string())
        );
        assert_eq!(
            split_dir_and_prefix("/tmp/"),
            ("/tmp/".to_string(), String::new())
        );
    }
}
