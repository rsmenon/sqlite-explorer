use ratatui::style::Color;
use std::cell::RefCell;

// ─── Theme choice ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ThemeChoice {
    Dark,
    Light,
}

impl ThemeChoice {
    /// Stable string form, persisted via `Store::set_setting("theme", ..)`.
    pub fn as_str(&self) -> &'static str {
        match self {
            ThemeChoice::Dark => "dark",
            ThemeChoice::Light => "light",
        }
    }
}

// ─── Theme preference (tri-state) ────────────────────────────────────────────

/// The user's persisted theme *preference*, as opposed to `ThemeChoice` (the
/// concrete, resolved palette). `Auto` defers to whatever `ThemeChoice` was
/// detected from the terminal at startup; `Dark`/`Light` are explicit
/// overrides. `t` in Settings cycles `Auto -> Dark -> Light -> Auto`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ThemePreference {
    Auto,
    Dark,
    Light,
}

impl ThemePreference {
    /// Stable string form, persisted via `Store::set_setting("theme", ..)`.
    /// Backward compatible: a pre-existing persisted `"dark"`/`"light"` value
    /// (from before this tri-state existed) still parses to the matching
    /// explicit variant; only a missing or unparseable value means `Auto`.
    pub fn as_str(&self) -> &'static str {
        match self {
            ThemePreference::Auto => "auto",
            ThemePreference::Dark => "dark",
            ThemePreference::Light => "light",
        }
    }

    /// Cycle `Auto -> Dark -> Light -> Auto`.
    pub fn cycle(self) -> Self {
        match self {
            ThemePreference::Auto => ThemePreference::Dark,
            ThemePreference::Dark => ThemePreference::Light,
            ThemePreference::Light => ThemePreference::Auto,
        }
    }

    /// Resolve to a concrete `ThemeChoice`: `Auto` defers to `detected` (the
    /// terminal's own background, detected once at startup); `Dark`/`Light`
    /// are explicit and ignore `detected` entirely.
    pub fn resolve(self, detected: ThemeChoice) -> ThemeChoice {
        match self {
            ThemePreference::Auto => detected,
            ThemePreference::Dark => ThemeChoice::Dark,
            ThemePreference::Light => ThemeChoice::Light,
        }
    }
}

impl std::str::FromStr for ThemePreference {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "auto" => Ok(ThemePreference::Auto),
            "dark" => Ok(ThemePreference::Dark),
            "light" => Ok(ThemePreference::Light),
            _ => Err(()),
        }
    }
}

// ─── Palette struct ───────────────────────────────────────────────────────────
//
// Every color here is either `Color::Reset` (pass the terminal's own
// foreground/background through untouched) or a named ANSI color
// (`Color::Blue`, `Color::DarkGray`, ...) that the *terminal* resolves to a
// concrete RGB value from the user's own color scheme. There is no
// `Color::Rgb(..)` anywhere in this module — that's the whole point: sqex
// adapts to whatever terminal palette (light or dark) it's running in,
// instead of forcing a fixed Gruvbox RGB palette on top of it. The one
// documented exception is edtui/syntect's SQL syntax highlighting
// (`src/ui/query.rs`), which paints per-token RGB foreground colors sourced
// from the `syntax_theme_name()` syntect theme — that's a third-party
// highlighter concern, not a color chosen by this module.
#[derive(Clone)]
pub struct ThemePalette {
    /// Elevated surface background (editor status line / selection, dialog
    /// button chrome, dialog/popup surfaces, active tab, row/cell
    /// selection) — an explicit color because these are all meaningful
    /// highlights, not passive panel backgrounds.
    pub bg_elevated: Color,
    /// Normal text. `Reset` — always paired with a `Reset` background, so it
    /// renders as the terminal's own default fg/bg pair (guaranteed
    /// legible).
    pub fg: Color,
    /// Emphasized text on an otherwise-`Reset` background. `Reset` + the
    /// caller adds `Modifier::BOLD` for the emphasis.
    pub fg_bright: Color,
    pub fg_mid: Color,
    pub fg_dim: Color,
    pub fg_muted: Color,
    /// Secondary highlight color for data values (matched filter text,
    /// sort column, pragma values, ...).
    pub accent: Color,
    /// Primary/brand accent — borders, titles, hint-bar keys, focus
    /// indicators. The terminal's blue, by explicit user request.
    pub accent_dim: Color,
    pub ok: Color,
    pub warn: Color,
    pub err: Color,
    pub border: Color,
    pub border_focus: Color,
    pub highlight_bg: Color,
    pub tab_active_bg: Color,
    pub tab_active_fg: Color,
    pub dialog_border: Color,
    pub dialog_bg: Color,
}

// ─── Dark palette ─────────────────────────────────────────────────────────────

// `dialog_bg` is `Reset`, not `DarkGray`, unlike the other elevated-surface
// tokens: every dialog/popup already sits behind a `Clear` widget and a
// colored border, so it doesn't need a painted backdrop to read as "on top" —
// and giving it its own DarkGray tone collided with `fg_dim`/`fg_mid`/
// `fg_muted` (also DarkGray), which made any dim-toned text drawn on a
// dialog surface invisible (fg == bg). Dialogs render as overlays: border +
// `Clear` erasing whatever was underneath. Light's `dialog_bg` stays `Gray`
// (distinct from its `DarkGray` dim text) since that pairing already works.
const DARK: ThemePalette = ThemePalette {
    bg_elevated: Color::DarkGray,
    fg: Color::Reset,
    fg_bright: Color::Reset,
    fg_mid: Color::DarkGray,
    fg_dim: Color::DarkGray,
    fg_muted: Color::DarkGray,
    accent: Color::Blue,
    accent_dim: Color::Blue,
    ok: Color::Green,
    warn: Color::Yellow,
    err: Color::Red,
    border: Color::DarkGray,
    border_focus: Color::Blue,
    highlight_bg: Color::DarkGray,
    tab_active_bg: Color::DarkGray,
    tab_active_fg: Color::Reset,
    dialog_border: Color::Blue,
    dialog_bg: Color::Reset,
};

// ─── Light palette ────────────────────────────────────────────────────────────
//
// Differs from `DARK` only in the "elevated surface" tone (`Gray` instead of
// `DarkGray`, so highlighted/dialog surfaces read as a shade *darker* than a
// light terminal background rather than a shade *lighter* than a dark one).
// Everything else — accents, status colors, dim text — uses the same named
// ANSI colors: they're resolved by the terminal's own light-mode palette, so
// they don't need separate values here.

const LIGHT: ThemePalette = ThemePalette {
    bg_elevated: Color::Gray,
    fg: Color::Reset,
    fg_bright: Color::Reset,
    fg_mid: Color::DarkGray,
    fg_dim: Color::DarkGray,
    fg_muted: Color::DarkGray,
    accent: Color::Blue,
    accent_dim: Color::Blue,
    ok: Color::Green,
    warn: Color::Yellow,
    err: Color::Red,
    border: Color::DarkGray,
    border_focus: Color::Blue,
    highlight_bg: Color::Gray,
    tab_active_bg: Color::Gray,
    tab_active_fg: Color::Reset,
    dialog_border: Color::Blue,
    dialog_bg: Color::Gray,
};

// ─── Thread-local palette ─────────────────────────────────────────────────────

thread_local! {
    static PALETTE: RefCell<ThemePalette> = const { RefCell::new(DARK) };
    static CURRENT_CHOICE: RefCell<ThemeChoice> = const { RefCell::new(ThemeChoice::Dark) };
}

pub fn set_theme(choice: ThemeChoice) {
    PALETTE.with(|p| {
        *p.borrow_mut() = match choice {
            ThemeChoice::Dark => DARK,
            ThemeChoice::Light => LIGHT,
        };
    });
    CURRENT_CHOICE.with(|c| {
        *c.borrow_mut() = choice;
    });
}

fn with_palette<F: FnOnce(&ThemePalette) -> Color>(f: F) -> Color {
    PALETTE.with(|p| f(&p.borrow()))
}

// ─── Public color accessors (same signatures as before) ───────────────────────

pub fn bg_elevated() -> Color {
    with_palette(|p| p.bg_elevated)
}
pub fn fg() -> Color {
    with_palette(|p| p.fg)
}
pub fn fg_bright() -> Color {
    with_palette(|p| p.fg_bright)
}
pub fn fg_mid() -> Color {
    with_palette(|p| p.fg_mid)
}
pub fn fg_dim() -> Color {
    with_palette(|p| p.fg_dim)
}
pub fn fg_muted() -> Color {
    with_palette(|p| p.fg_muted)
}
pub fn accent() -> Color {
    with_palette(|p| p.accent)
}
pub fn accent_dim() -> Color {
    with_palette(|p| p.accent_dim)
}
pub fn ok() -> Color {
    with_palette(|p| p.ok)
}
pub fn warn() -> Color {
    with_palette(|p| p.warn)
}
pub fn err() -> Color {
    with_palette(|p| p.err)
}
pub fn col_type() -> Color {
    fg_dim()
}
pub fn border_focus() -> Color {
    with_palette(|p| p.border_focus)
}
pub fn border() -> Color {
    with_palette(|p| p.border)
}
pub fn highlight_bg() -> Color {
    with_palette(|p| p.highlight_bg)
}
pub fn tab_active_bg() -> Color {
    with_palette(|p| p.tab_active_bg)
}
pub fn tab_active_fg() -> Color {
    with_palette(|p| p.tab_active_fg)
}
pub fn dialog_border() -> Color {
    with_palette(|p| p.dialog_border)
}
pub fn dialog_bg() -> Color {
    with_palette(|p| p.dialog_bg)
}

/// Returns the syntect theme name for the current palette (edtui's SQL
/// syntax highlighter). This is the one place genuine RGB colors still
/// reach the screen — syntect resolves these theme names to per-token RGB
/// foreground colors internally. Both bundled themes paint no per-token
/// background, so they compose safely with our `Reset`-background editor.
pub fn syntax_theme_name() -> &'static str {
    CURRENT_CHOICE.with(|c| match *c.borrow() {
        ThemeChoice::Dark => "gruvbox-dark",
        ThemeChoice::Light => "gruvbox-light",
    })
}
