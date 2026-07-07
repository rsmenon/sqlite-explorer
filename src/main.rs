use anyhow::Result;
use clap::{CommandFactory, Parser};
use crossterm::event;
use std::time::Duration;

mod app;
mod db;
mod export;
mod sql;
mod store;
mod theme;
mod types;
mod ui;

use app::{App, PendingWork, SELECTION_LOAD_DEBOUNCE};
use theme::ThemeChoice;

#[derive(Parser)]
#[command(
    name = "sqex",
    about = "SQLite catalog and table explorer",
    version = env!("CARGO_PKG_VERSION")
)]
struct Cli {
    /// Path to a SQLite database file
    db_path: Option<String>,

    /// Open the database writable — enables ANALYZE and write statements;
    /// without it SQLite rejects all writes (the default is read-only)
    #[arg(long)]
    write: bool,

    /// Print a shell completion script to stdout and exit (10)
    #[arg(long, hide = true, value_enum)]
    completions: Option<CompletionShell>,

    /// Print the man page (roff) to stdout and exit (10)
    #[arg(long, hide = true)]
    man_page: bool,
}

/// The shells sqex actually documents completions for — a deliberate subset
/// of `clap_complete::Shell`'s full list (which also has PowerShell, Elvish).
#[derive(Clone, Copy, clap::ValueEnum)]
enum CompletionShell {
    Bash,
    Zsh,
    Fish,
}

impl From<CompletionShell> for clap_complete::Shell {
    fn from(s: CompletionShell) -> Self {
        match s {
            CompletionShell::Bash => clap_complete::Shell::Bash,
            CompletionShell::Zsh => clap_complete::Shell::Zsh,
            CompletionShell::Fish => clap_complete::Shell::Fish,
        }
    }
}

/// Detects whether the terminal has a light or dark background, for the
/// default theme when the user hasn't made an explicit choice yet (the `t`
/// toggle in Settings persists an explicit choice that always wins over
/// this afterward — see `App::new`).
///
/// This MUST run before `ratatui::init()` sets up the alternate screen /
/// raw mode: the detection itself briefly toggles raw mode to write an OSC
/// "what's your background color" query to stdout and read the terminal's
/// reply from stdin (with a ~100ms timeout baked into `terminal-light`),
/// then restores the previous mode. Running it after `ratatui::init()`
/// would race the crossterm event loop for stdin bytes. In tmux (and any
/// terminal that doesn't answer the query) this simply times out and falls
/// back to Dark.
fn detect_theme() -> ThemeChoice {
    match terminal_light::luma() {
        Ok(luma) if luma > 0.6 => ThemeChoice::Light,
        Ok(_) => ThemeChoice::Dark,
        Err(_) => ThemeChoice::Dark,
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    // (10) Exit immediately, before any terminal setup or DB access — these
    // are one-shot generators, not TUI-launching flags.
    if let Some(shell) = cli.completions {
        let mut cmd = Cli::command();
        let name = cmd.get_name().to_string();
        clap_complete::generate(
            clap_complete::Shell::from(shell),
            &mut cmd,
            name,
            &mut std::io::stdout(),
        );
        return Ok(());
    }
    if cli.man_page {
        let cmd = Cli::command();
        clap_mangen::Man::new(cmd).render(&mut std::io::stdout())?;
        return Ok(());
    }

    let detected_theme = detect_theme();
    let mut terminal = ratatui::init();

    // Discard any input events that queued up while detection was toggling
    // raw mode (or that arrived before the alternate screen was up) so they
    // don't leak into the app as phantom keystrokes.
    while event::poll(Duration::ZERO)? {
        let _ = event::read()?;
    }

    // Read-only unless `--write` was passed (2): sqex is an inspection tool
    // by default — see `App::readonly`.
    let result = run(&mut terminal, cli.db_path, detected_theme, !cli.write);
    ratatui::restore();
    result
}

fn run(
    terminal: &mut ratatui::DefaultTerminal,
    db_path: Option<String>,
    detected_theme: ThemeChoice,
    readonly: bool,
) -> Result<()> {
    let mut app = App::new(db_path, detected_theme, readonly);

    // Dirty-flag rendering (6a): only call `terminal.draw` when something
    // actually changed — after a handled input event (any `Event` variant:
    // key, resize, paste, ...), after `pending_query`/`pending_work`
    // execution, and once at startup (`dirty` starts `true`). With no
    // activity and no live status message the loop settles into poll-only
    // (blocked in the OS, not spinning) — idle CPU stays near zero. Note
    // that the three deferred-work blocks below `continue` immediately
    // after setting `dirty`, so the draw at the top of the loop always
    // happens on the very next iteration instead of falling through into a
    // potentially very long `event::poll` with a stale frame still on
    // screen.
    let mut dirty = true;

    loop {
        if dirty {
            terminal.draw(|frame| ui::render(&mut app, frame))?;
            dirty = false;
        }

        // Execute pending query (deferred to allow one frame with "Running..." status)
        if app.query.pending_query.is_some() {
            app.run_query();
            if matches!(app.query.results, Some(Ok(_))) {
                app.query.focus = app::QueryPanel::Results;
            }
            dirty = true;
        }

        // Execute other deferred blocking work (11) — same one-frame-first
        // pattern as `pending_query`, generalized to `#` exact count and
        // ANALYZE (both synchronous and potentially slow on a large table).
        if let Some(work) = app.pending_work.take() {
            match work {
                PendingWork::ExactCount => app.exact_row_count(),
                PendingWork::Analyze(table) => app.run_analyze(&table),
            }
            dirty = true;
        }

        // Debounced sidebar heavy load (UX-H): 120ms after the last
        // selection-changing sidebar keystroke (j/k/Up/Down navigation, or
        // sidebar-search typing) with no further reset, run the expensive
        // half of `load_selected_item` (table stats, preview fetch, lazy
        // right-tab reload) — same deferred-work spirit as `pending_work`
        // above, but time-based rather than one-tick, so rapid navigation
        // coalesces into a single expensive reload instead of one per
        // keystroke.
        if let Some(at) = app.pending_selection_load
            && at.elapsed() >= SELECTION_LOAD_DEBOUNCE
        {
            app.pending_selection_load = None;
            app.load_selected_item_heavy();
            dirty = true;
        }

        // Deferred work just changed state — redraw now instead of sitting in
        // poll with a stale frame (results/preview would otherwise not appear
        // until the next input event). `continue` is safe: `app.quit` is only
        // ever set inside the poll/handle_event section below, so skipping
        // the bottom-of-loop quit check on this iteration cannot swallow a
        // quit.
        if dirty {
            continue;
        }

        // Poll timeout: while the status footer is showing an unexpired
        // message, wake up roughly every 100ms so it can be cleared close to
        // on time even with zero input; otherwise wait far longer (nothing
        // else needs a periodic wake-up) — this, not the timeout value
        // itself, is what keeps idle CPU near zero (no per-frame draws, no
        // busy polling). A pending debounced selection load (above) also
        // needs a timely wake-up, so it's factored into the same minimum.
        let mut poll_timeout = match &app.status_message {
            Some((_, at)) if at.elapsed() < ui::STATUS_MESSAGE_TTL => {
                (ui::STATUS_MESSAGE_TTL - at.elapsed()).min(Duration::from_millis(100))
            }
            _ => Duration::from_secs(3600),
        };
        if let Some(at) = app.pending_selection_load {
            poll_timeout = poll_timeout.min(SELECTION_LOAD_DEBOUNCE.saturating_sub(at.elapsed()));
        }

        if event::poll(poll_timeout)? {
            let ev = event::read()?;
            app.handle_event(ev);
            dirty = true;
        } else if app
            .status_message
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() >= ui::STATUS_MESSAGE_TTL)
        {
            // The status message just crossed its TTL during this wait with
            // no input arriving — force one more redraw so the footer
            // actually disappears instead of lingering visually until the
            // next keypress.
            dirty = true;
        }

        if app.quit {
            break;
        }
    }

    Ok(())
}
