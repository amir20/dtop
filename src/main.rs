mod cli;
mod core;
mod docker;
mod ui;

// Test-only allocation counting allocator, used by allocation-regression tests.
#[cfg(test)]
mod alloc_counter;

#[cfg(test)]
#[global_allocator]
static GLOBAL_ALLOC: alloc_counter::CountingAllocator = alloc_counter::CountingAllocator;

use clap::Parser;
use clap::builder::styling::{AnsiColor, Effects, Styles};
use crossterm::{
    clipboard::CopyToClipboard,
    execute, queue,
    terminal::{
        BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen,
        disable_raw_mode, enable_raw_mode,
    },
};
use ratatui::{Terminal, backend::CrosstermBackend};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, IsTerminal, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;
use tracing::warn;
use tracing_subscriber::EnvFilter;

use cli::config::Config;
use cli::connect::{establish_connections, spawn_remaining_connections_handler};
use core::app_state::AppState;
use core::system_stats::system_stats_worker;
use core::theme::{self, ThemeSetup, Themes};
use core::types::{AppEvent, Column, ColumnConfig, RenderAction, SortDirection, SortState};
use docker::connection::{DockerHost, container_manager};
use ui::app_logos;
use ui::appearance::BackgroundWatch;
use ui::hyperlinks::HyperlinkMode;
use ui::icons::{IconMode, IconStyle};
use ui::input::keyboard_worker;
use ui::log_links::{LinkWriter, write_links};
use ui::program_status::ProgramStatus;
use ui::render::{UiStyles, cleanup_expired_errors, render_ui};
use ui::terminal_probe;
use ui::window_title::{POP_TITLE, PUSH_TITLE, WindowTitle};

/// Configuration for the event loop
struct EventLoopConfig {
    icon_style: IconStyle,
    /// Terminal background color, if it answered OSC 11
    background: Option<(u8, u8, u8)>,
    /// Whether the terminal draws kitty Unicode placeholders, for app logos
    app_logos: bool,
    hyperlinks: bool,
    show_all: bool,
    sort_field: Column,
    sort_direction: Option<SortDirection>,
    column_config: ColumnConfig,
    config_path: Option<std::path::PathBuf>,
    stats_header: bool,
    /// Whether log lines lead with dtop's timestamp
    timestamps: bool,
    header_visible: Arc<AtomicBool>,
    panes: Option<ui::panes::Panes>,
    /// `dtop logs <id>`
    logs_only: Option<String>,
    themes: Themes,
    /// Reply to a background query still on its way
    awaiting_background: Arc<AtomicBool>,
    pane_theme: Option<String>,
    /// Shown once at startup
    theme_warning: Option<String>,
}

/// Returns custom styles for CLI help output
fn get_styles() -> Styles {
    Styles::styled()
        .header(AnsiColor::Green.on_default() | Effects::BOLD)
        .usage(AnsiColor::Cyan.on_default() | Effects::BOLD)
        .literal(AnsiColor::BrightBlue.on_default())
        .placeholder(AnsiColor::Yellow.on_default())
        .error(AnsiColor::Red.on_default() | Effects::BOLD)
        .valid(AnsiColor::Green.on_default())
        .invalid(AnsiColor::Red.on_default())
}

/// Docker container monitoring TUI
#[derive(Parser, Debug)]
#[command(
    author,
    version,
    about,
    long_about = None,
    styles = get_styles()
)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,

    /// Path to a config file to use instead of the default locations
    ///
    /// The file must exist. --host still replaces its hosts, and Ctrl-S saves
    /// preferences back to it.
    #[arg(short = 'c', long, verbatim_doc_comment, value_name = "PATH")]
    config: Option<std::path::PathBuf>,

    /// Docker host(s) to connect to. Can be specified multiple times.
    ///
    /// Examples:
    ///   --host local                    (Connect to local Docker daemon / active Docker context)
    ///   --host unix:///path/docker.sock (Connect to a specific Unix socket)
    ///   --host ssh://user@host          (Connect via SSH)
    ///   --host ssh://user@host:2222     (Connect via SSH with custom port)
    ///   --host tcp://host:2375          (Connect via TCP to remote Docker daemon)
    ///   --host tls://host:2376          (Connect via TLS)
    ///   --host local --host ssh://user@server1 --host tls://server2:2376  (Multiple hosts)
    ///
    /// For TLS connections, set DOCKER_CERT_PATH to a directory containing:
    ///   key.pem, cert.pem, and ca.pem
    ///
    /// "local" follows the Docker CLI's endpoint resolution: it honors DOCKER_HOST,
    /// DOCKER_CONTEXT, and the active `docker context` from ~/.docker/config.json.
    ///
    /// If not specified, will use config file or default to "local"
    #[arg(short = 'H', long, verbatim_doc_comment)]
    host: Vec<String>,

    /// Icon style to use for the UI
    ///
    /// Options:
    ///   auto     - Nerd Font icons on terminals that ship them built in
    ///              (Ghostty, WezTerm, kitty >= 0.36), Unicode elsewhere (default)
    ///   unicode  - Standard Unicode icons (works everywhere)
    ///   nerd     - Nerd Font icons (requires Nerd Font installed)
    #[arg(short = 'i', long, verbatim_doc_comment)]
    icons: Option<String>,

    /// Render container names as clickable OSC 8 hyperlinks to Dozzle
    ///
    /// Only applies to hosts with a `dozzle` URL configured. Unlike the 'o' key,
    /// this works over SSH because the link is resolved by your local terminal.
    ///
    /// Options:
    ///   auto    - Enable on terminals known to support OSC 8 (default)
    ///   always  - Always render links (use inside tmux with
    ///             `set -ga terminal-features "*:hyperlinks"`)
    ///   never   - Never render links
    #[arg(long, verbatim_doc_comment, value_name = "MODE")]
    hyperlinks: Option<String>,

    /// Filter containers (can be specified multiple times)
    ///
    /// Examples:
    ///   --filter status=running
    ///   --filter name=nginx
    ///   --filter label=com.example.version=1.0
    ///   --filter ancestor=ubuntu:24.04
    ///
    /// Multiple filters of the same type use OR logic:
    ///   --filter status=running --filter status=paused
    ///
    /// Different filter types use AND logic:
    ///   --filter status=running --filter name=nginx
    ///
    /// Available filters:
    ///   id, name, label, status, ancestor, before, since,
    ///   volume, network, publish, expose, health, exited
    ///
    /// Note: status, health and exited apply when the list is loaded; a
    /// container that changes later stays listed.
    #[arg(short = 'f', long = "filter", verbatim_doc_comment)]
    filter: Vec<String>,

    /// Show all containers (default shows only running containers)
    ///
    /// By default, dtop only shows running containers.
    /// Use this flag to show all containers including stopped, exited, and paused containers.
    ///
    /// Note: This flag can only enable showing all containers, not disable it.
    /// If your config file has 'all: true', you'll need to edit the config file
    /// or press 'a' in the UI to toggle back to showing only running containers.
    ///
    /// This is equivalent to pressing 'a' in the UI to toggle show all.
    #[arg(short = 'a', long = "all", verbatim_doc_comment)]
    all: bool,

    /// Open Shell and Logs in a terminal pane beside dtop instead of taking
    /// over its screen. Applies inside tmux, or inside Rex with its CLI on PATH.
    /// Also set with `panes: true` in the config file.
    #[arg(long)]
    panes: bool,

    /// Default sort field for container list
    ///
    /// Options:
    ///   uptime  - Sort by time since the container last started (default, newest first)
    ///   name    - Sort by container name (alphabetically)
    ///   cpu     - Sort by CPU usage (highest first)
    ///   memory  - Sort by memory usage (highest first)
    ///
    /// You can also use short forms: u, n, c, m
    ///
    /// The sort direction can be toggled in the UI by pressing the same key again.
    #[arg(short = 's', long = "sort", verbatim_doc_comment)]
    sort: Option<String>,

    /// Color theme: a name in ~/.config/dtop/themes, or a path to a theme file
    ///
    /// `light:<name>,dark:<name>` follows the terminal between light and dark.
    /// Also set with `theme` in the config file. "default" is built in.
    #[arg(long, verbatim_doc_comment, value_name = "NAME")]
    theme: Option<String>,
}

#[derive(clap::Subcommand, Debug)]
enum Command {
    /// Update dtop to the latest version
    #[cfg(feature = "self-update")]
    Update,
    /// Open a shell in a container, then exit (used by --panes)
    Shell {
        /// Container ID (or a prefix of it)
        container: String,
    },
    /// Show a container's logs in dtop's log view, then exit (used by --panes)
    Logs {
        /// Container ID (or a prefix of it)
        container: String,
    },
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Setup logging
    setup_logging()?;

    // Parse command line arguments
    let args = Args::parse();

    // Handle subcommands that don't need the Tokio runtime
    #[cfg(feature = "self-update")]
    if matches!(args.command, Some(Command::Update)) {
        return cli::update::run_update();
    }

    // Run the main TUI in async context
    match run_async(args) {
        // The error is already on screen; exit non-zero without printing it again
        Err(e) if e.is::<AlreadyReported>() => std::process::exit(1),
        result => result,
    }
}

/// An error already shown to the user (`dtop shell` holds it on screen)
#[derive(Debug)]
struct AlreadyReported;

impl std::fmt::Display for AlreadyReported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("already reported")
    }
}

impl std::error::Error for AlreadyReported {}

#[tokio::main]
async fn run_async(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    // Determine if CLI hosts were explicitly provided
    let cli_provided = !args.host.is_empty();

    // An explicit --config is always loaded; otherwise load config file only if CLI hosts not provided
    let (config, config_path) = if let Some(path) = args.config.clone() {
        (Config::load_from(&path)?, Some(path))
    } else if cli_provided {
        // User explicitly provided --host, don't load config for hosts. Ctrl-S still
        // saves to the file a plain `dtop` would load (it only rewrites preference
        // keys), so it doesn't create a ~/.config/dtop/config.yaml that shadows it.
        // A found file that isn't a dtop config isn't one to write to.
        // The theme is the one setting that still applies: it isn't about hosts.
        let (found, path) = Config::load_with_path().ok().unzip();
        let config = Config {
            theme: found.and_then(|config| config.theme),
            ..Config::default()
        };
        (config, path.flatten())
    } else {
        // Load config file if it exists
        Config::load_with_path()?
    };

    // Merge config with CLI args (CLI takes precedence)
    let merged_config = if cli_provided {
        // User explicitly provided --host, use CLI args
        config.merge_with_cli_hosts(
            args.host.clone(),
            false,
            args.filter.clone(),
            args.all,
            args.sort.clone(),
        )
    } else if !config.hosts.is_empty() {
        // No CLI args but config has hosts, use config
        if let Some(ref path) = config_path {
            eprintln!("Loaded config from: {}", path.display());
        }
        config.merge_with_cli_hosts(
            vec!["local".to_string()],
            true,
            args.filter.clone(),
            args.all,
            args.sort.clone(),
        )
    } else {
        // Neither CLI nor config provided hosts, use default "local"
        config.merge_with_cli_hosts(
            vec!["local".to_string()],
            true,
            args.filter.clone(),
            args.all,
            args.sort.clone(),
        )
    };

    // Determine icon mode (CLI takes precedence over config). Auto is resolved
    // once the terminal is in raw mode.
    let icon_mode = args
        .icons
        .as_deref()
        .or(merged_config.icons.as_deref())
        .map(|value| {
            value.parse::<IconMode>().unwrap_or_else(|err| {
                warn!("{err}; falling back to auto");
                IconMode::default()
            })
        })
        .unwrap_or_default();

    // Determine hyperlink mode (CLI takes precedence over config)
    let hyperlink_mode = args
        .hyperlinks
        .as_deref()
        .or(merged_config.hyperlinks.as_deref())
        .map(|value| {
            value.parse::<HyperlinkMode>().unwrap_or_else(|err| {
                warn!("{err}; falling back to auto");
                HyperlinkMode::default()
            })
        })
        .unwrap_or_default();
    let hyperlinks = hyperlink_mode.enabled();

    // Determine show_all setting (CLI or config, defaults to false)
    let show_all = merged_config.all.unwrap_or(false);

    // Determine sort field (CLI or config, defaults to Uptime)
    let sort_field = merged_config
        .sort
        .as_ref()
        .and_then(|s| Column::from_sort_str(s))
        .unwrap_or(Column::Uptime);

    // Determine sort direction (from config, None means use column's default)
    let sort_direction = merged_config
        .sort_direction
        .as_ref()
        .and_then(|s| match s.as_str() {
            "asc" => Some(SortDirection::Ascending),
            "desc" => Some(SortDirection::Descending),
            _ => None,
        });

    let column_config = if let Some(ref cols) = merged_config.columns {
        ColumnConfig::from_config_strings(cols)
    } else {
        ColumnConfig::default()
    };

    // Piped or redirected: print one plain table instead of drawing the TUI
    if args.command.is_none() && !io::stdout().is_terminal() {
        let sort = SortState::new_with_direction(sort_field, sort_direction);
        return cli::snapshot::run(
            &merged_config,
            show_all,
            sort,
            &column_config.visible_columns(),
        )
        .await;
    }

    // Load before connecting, so a bad theme fails at once
    let ThemeSetup {
        themes,
        pane_arg: pane_theme,
        warning: theme_warning,
    } = ThemeSetup::load(args.theme.clone(), merged_config.theme.as_ref())?;
    if let Some(warning) = &theme_warning {
        warn!("{warning}");
    }

    // Create event channel
    let (tx, mut rx) = mpsc::channel::<AppEvent>(EVENT_CHANNEL_CAPACITY);

    // Establish connections to all configured hosts
    let connection_result = establish_connections(&merged_config, tx.clone()).await?;

    // `dtop shell <id>`: just the shell, on the first host
    if let Some(Command::Shell { container }) = &args.command {
        let result = connection_result
            .first_host
            .run_shell_session(container)
            .await;
        // The session ends by re-entering dtop's screen; there is none to return to
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
        if let Err(e) = result {
            // A pane closes when dtop exits, so hold the error on screen
            eprintln!("{e}\n\nPress Enter to close");
            let _ = io::stdin().read_line(&mut String::new());
            // Already shown. Returned rather than `process::exit`, so the
            // runtime shuts down and SSH masters are closed on the way out
            return Err(AlreadyReported.into());
        }
        return Ok(());
    }
    let logs_only = match &args.command {
        Some(Command::Logs { container }) => Some(container.clone()),
        _ => None,
    };

    // Store first connected host
    let mut connected_hosts: HashMap<String, DockerHost> = HashMap::new();
    connected_hosts.insert(
        connection_result.first_host.host_id.clone(),
        connection_result.first_host.clone(),
    );

    // Shared with the stats samplers so they idle while the header is hidden
    let stats_header = merged_config.stats_header.unwrap_or(true);
    let header_visible = Arc::new(AtomicBool::new(stats_header));

    // Start container manager for first host
    docker::remote_stats::spawn_for_host(&connection_result.first_host, &tx, &header_visible);
    spawn_container_manager(connection_result.first_host, tx.clone());

    // Handle remaining connections in background
    spawn_remaining_connections_handler(
        connection_result.remaining_rx,
        tx.clone(),
        Arc::clone(&header_visible),
    );

    // The machine's own metrics only mean something next to a host that runs on it
    if merged_config.hosts.iter().any(|h| h.host == "local") {
        let tx = tx.clone();
        let header_visible = Arc::clone(&header_visible);
        std::thread::spawn(move || system_stats_worker(tx, header_visible));
    }

    // Create pause flag for keyboard worker
    let keyboard_paused = Arc::new(AtomicBool::new(false));

    // Setup terminal
    let mut terminal = setup_terminal()?;

    // Ask the terminal what it is before the keyboard worker starts reading
    // stdin, or the worker would swallow the reply
    let reply = terminal_probe::probe();
    let icon_style = icon_mode.resolve(reply.name.as_deref());

    // Spawn keyboard worker in blocking thread
    let awaiting_background = Arc::new(AtomicBool::new(false));
    spawn_keyboard_worker(
        tx.clone(),
        keyboard_paused.clone(),
        Arc::clone(&awaiting_background),
    );

    // Owned here so `cleanup_terminal` can undo what they wrote to the
    // terminal even when the event loop fails
    let app_logos = merged_config.app_logos.unwrap_or(true)
        && app_logos::terminal_supports_logos(reply.name.as_deref());
    let mut logos = app_logos::Uploads::new(app_logos);
    let mut program_status = ProgramStatus::for_terminal();

    // Run main event loop
    let result = run_event_loop(
        &mut terminal,
        &mut rx,
        tx.clone(),
        connected_hosts,
        keyboard_paused,
        &mut logos,
        &mut program_status,
        EventLoopConfig {
            icon_style,
            background: reply.background,
            app_logos,
            hyperlinks,
            show_all,
            sort_field,
            sort_direction,
            column_config,
            // Ctrl-S saves here; the default path is used only when no config exists
            config_path,
            stats_header,
            timestamps: merged_config.timestamps.unwrap_or(true),
            header_visible,
            // Like --all, the flag can only turn panes on
            panes: ui::panes::Panes::detect(args.panes || merged_config.panes.unwrap_or(false)),
            logs_only,
            themes,
            awaiting_background,
            pane_theme,
            theme_warning,
        },
    )
    .await;

    // Restore the terminal (and clear dtop's status records) even when the
    // loop failed, then report the failure
    // The loop's own error is the one worth reporting
    let cleanup = cleanup_terminal(&mut terminal, &program_status, &logos);
    result?;
    cleanup
}

/// Sets up the terminal for TUI rendering
fn setup_terminal() -> Result<Terminal<CrosstermBackend<io::Stdout>>, Box<dyn std::error::Error>> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    // Save the title dtop is about to replace, restored in `cleanup_terminal`
    write!(stdout, "{PUSH_TITLE}")?;
    let backend = CrosstermBackend::new(stdout);
    Ok(Terminal::new(backend)?)
}

/// Restores the terminal to its original state
fn cleanup_terminal(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    program_status: &ProgramStatus,
    logos: &app_logos::Uploads,
) -> Result<(), Box<dyn std::error::Error>> {
    // dtop's `error` status records and the logos' images would otherwise
    // outlive the process. Best-effort: if stdout is gone (e.g. the SSH
    // session dropped), the restore steps below must still run.
    let _ = write_raw(terminal, &program_status.clear_all());
    let _ = write_raw(terminal, &logos.delete_all());
    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    write!(terminal.backend_mut(), "{POP_TITLE}")?;
    terminal.show_cursor()?;
    Ok(())
}

/// Spawns the container manager task for a specific host
fn spawn_container_manager(docker_host: DockerHost, tx: mpsc::Sender<AppEvent>) {
    tokio::spawn(async move {
        container_manager(docker_host, tx).await;
    });
}

/// Spawns the keyboard input worker thread
fn spawn_keyboard_worker(
    tx: mpsc::Sender<AppEvent>,
    paused: Arc<AtomicBool>,
    awaiting_background: Arc<AtomicBool>,
) {
    std::thread::spawn(move || {
        keyboard_worker(tx, paused, awaiting_background);
    });
}

/// Main event loop that processes events and renders the UI
#[allow(clippy::too_many_arguments)]
async fn run_event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    rx: &mut mpsc::Receiver<AppEvent>,
    tx: mpsc::Sender<AppEvent>,
    connected_hosts: HashMap<String, DockerHost>,
    keyboard_paused: Arc<AtomicBool>,
    logos: &mut app_logos::Uploads,
    program_status: &mut ProgramStatus,
    config: EventLoopConfig,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut state = AppState::new(
        connected_hosts,
        tx,
        config.show_all,
        config.sort_field,
        config.sort_direction,
        config.column_config,
        config.config_path,
    );
    state.header_visible = config.header_visible;
    state.set_show_system_header(config.stats_header);
    state.show_log_timestamps = config.timestamps;
    state.panes = config.panes;
    state.logs_only = config.logs_only;
    state.pane_theme = config.pane_theme;
    if let Some(warning) = &config.theme_warning {
        state.show_notification_for(warning, Duration::from_secs(10), true);
    }
    let draw_interval = Duration::from_millis(500); // Refresh UI every 500ms
    let mut last_draw = std::time::Instant::now();

    // Pre-allocate styles to avoid recreation every frame
    let themes = config.themes;
    let mut terminal_background = config.background;
    let theme = themes.pick(terminal_background);
    theme::set_log_colors(theme.logs);
    let mut styles = UiStyles::with_icon_style(config.icon_style)
        .with_hyperlinks(config.hyperlinks)
        .with_theme(theme, terminal_background)
        .with_app_logos(config.app_logos);
    logos.set_light_background(styles.light_background);
    let follows_terminal = themes.follows_terminal() && terminal_background.is_some();
    theme::set_log_colors_can_change(follows_terminal);
    let mut background_watch = BackgroundWatch::new(follows_terminal, config.awaiting_background);

    // Which cells the terminal holds as log view hyperlinks
    let mut links = LinkWriter::default();

    // Paint once up front. `process_events` blocks for up to `draw_interval`
    // waiting for the first event, so without this the terminal stays empty for
    // half a second even when the container list arrives immediately.
    draw(terminal, &mut state, &styles, logos, &mut links)?;

    let mut window_title = WindowTitle::default();

    while !state.should_quit {
        let title = window_title.update(&state);
        if !title.is_empty() {
            write_raw(terminal, &title)?;
        }

        report_program_status(terminal, program_status, &state)?;

        if let Some(query) = background_watch.due() {
            write_raw(terminal, query)?;
        }

        // Wait for events with timeout - handles both throttling and waiting
        let action = process_events(rx, &mut state, draw_interval).await;

        // OSC 52: the terminal puts the text on the system clipboard, which
        // also works over SSH since the user's local terminal does the copy
        // Best-effort: a failed copy shouldn't end the session
        if let Some(text) = state.clipboard_request.take() {
            let _ = execute!(
                terminal.backend_mut(),
                CopyToClipboard::to_clipboard_from(text)
            );
        }

        if let Some(color) = state.terminal_background.take()
            && terminal_background != Some(color)
        {
            terminal_background = Some(color);
            let theme = themes.pick(terminal_background);
            theme::set_log_colors(theme.logs);
            styles = styles.with_theme(theme, terminal_background);
            logos.set_light_background(styles.light_background);
            if let Some(log_state) = &mut state.log_state {
                log_state.restyle();
            }
            // Redrawn cells lose their hyperlinks, so write them again
            links.forget();
            draw(terminal, &mut state, &styles, logos, &mut links)?;
            last_draw = std::time::Instant::now();
        }

        // Clean up expired connection errors outside of render
        cleanup_expired_errors(&mut state);

        match action {
            RenderAction::StartShell(container_key) => {
                // Handle shell request - this takes over the terminal
                if let Some(host) = state.connected_hosts.get(&container_key.host_id) {
                    background_watch.settle().await;

                    // Pause keyboard worker during shell session
                    keyboard_paused.store(true, Ordering::Relaxed);

                    // Run shell session - this blocks until shell exits
                    let result = host.run_shell_session(&container_key.container_id).await;
                    if let Err(e) = result {
                        tracing::error!("Shell session error: {}", e);
                        // The runtime's own message went to the screen the TUI covers
                        state.show_notification_for(&e.to_string(), Duration::from_secs(6), true);
                    }

                    // Resume keyboard worker
                    keyboard_paused.store(false, Ordering::Relaxed);

                    // Force full redraw after returning from shell. The shell
                    // may have retitled the tab, and leaving the alternate
                    // screen dropped the logos' images (kitty, Ghostty, Rex),
                    // so both are sent again
                    terminal.clear()?;
                    logos.forget_sent();
                    links.forget();
                    window_title = WindowTitle::default();
                    draw(terminal, &mut state, &styles, logos, &mut links)?;
                    last_draw = std::time::Instant::now();
                }
            }
            RenderAction::Render => {
                // Force draw requested
                draw(terminal, &mut state, &styles, logos, &mut links)?;
                last_draw = std::time::Instant::now();
            }
            RenderAction::None => {
                // Check if we should draw based on interval
                if last_draw.elapsed() >= draw_interval {
                    draw(terminal, &mut state, &styles, logos, &mut links)?;
                    last_draw = std::time::Instant::now();
                }
            }
        }
    }

    background_watch.settle().await;
    Ok(())
}

/// Draws one frame inside a synchronized update (mode 2026), so the terminal
/// paints it whole instead of showing a half-redrawn screen (tearing, or
/// flicker over a slow SSH link). Terminals without it ignore both sequences.
///
/// New containers' app logos are uploaded first, so each logo is in the
/// terminal before its placeholder cells are drawn.
fn draw(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    state: &mut AppState,
    styles: &UiStyles,
    logos: &mut app_logos::Uploads,
    links: &mut LinkWriter,
) -> io::Result<()> {
    let uploads = logos.pending(state);
    if !uploads.is_empty() {
        write_raw(terminal, &uploads)?;
    }
    queue!(terminal.backend_mut(), BeginSynchronizedUpdate)?;
    let drawn = terminal
        .draw(|f| render_ui(f, state, styles))
        .map(|frame| links.plan(frame.buffer, &state.log_links));
    // The log view's URLs, as hyperlinks over the frame just drawn
    let linked = match &drawn {
        Ok(writes) => write_links(terminal.backend_mut(), writes),
        Err(_) => Ok(()),
    };
    // End the update even if the draw failed, or the terminal stops painting
    execute!(terminal.backend_mut(), EndSynchronizedUpdate)?;
    drawn?;
    linked
}

/// Tells the terminal what dtop is doing, if that changed (OSC 7501)
fn report_program_status(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    program_status: &mut ProgramStatus,
    state: &AppState,
) -> io::Result<()> {
    let update = program_status.update(state);
    if update.is_empty() {
        return Ok(());
    }
    write_raw(terminal, &update)
}

/// Writes escape sequences straight to the terminal, outside ratatui's buffer:
/// they print nothing, and a cell can't carry them without corrupting the row.
/// Only called between draws, when ratatui has already flushed its frame.
fn write_raw(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    sequences: &str,
) -> io::Result<()> {
    let backend = terminal.backend_mut();
    backend.write_all(sequences.as_bytes())?;
    backend.flush()
}

/// Events the channel holds, and the most handled between two draws
const EVENT_CHANNEL_CAPACITY: usize = 1000;

/// Processes all pending events from the event channel
/// Waits with timeout for at least one event, then drains all pending events
/// Returns the action to take after processing events
async fn process_events(
    rx: &mut mpsc::Receiver<AppEvent>,
    state: &mut AppState,
    timeout: Duration,
) -> RenderAction {
    // Wait for first event with timeout
    let mut result = match tokio::time::timeout(timeout, rx.recv()).await {
        Ok(Some(event)) => state.handle_event(event),
        Ok(None) => {
            // Channel closed
            state.should_quit = true;
            return RenderAction::None;
        }
        Err(_) => {
            // Timeout - no events
            return RenderAction::None;
        }
    };

    // If we got a shell request, return immediately
    if matches!(result, RenderAction::StartShell(_)) {
        return result;
    }

    // Drain pending events without blocking. Bounded, so a log that arrives as
    // fast as it is handled can't hold off drawing, and so a quit is acted on
    for _ in 0..EVENT_CHANNEL_CAPACITY {
        if state.should_quit {
            break;
        }
        let Ok(event) = rx.try_recv() else { break };
        let action = state.handle_event(event);

        // StartShell takes priority
        if matches!(action, RenderAction::StartShell(_)) {
            return action;
        }

        // Render takes priority over None
        if matches!(action, RenderAction::Render) {
            result = RenderAction::Render;
        }
    }

    result
}

fn setup_logging() -> Result<(), Box<dyn std::error::Error>> {
    // Check if DEBUG is enabled
    if std::env::var("DEBUG").is_ok() {
        let log_file = File::create("debug.log")?;

        tracing_subscriber::fmt()
            .with_writer(log_file)
            .with_env_filter(
                EnvFilter::builder()
                    .with_default_directive("dtop=debug".parse()?)
                    .from_env_lossy(),
            )
            .with_ansi(false)
            .init();
    }

    Ok(())
}
