use chrono::{DateTime, Utc};
use ratatui::text::Line;
use std::str::FromStr;
use tokio::sync::mpsc;

use crate::core::log_wrap::wrapped_rows;
use crate::docker::logs::LogEntry;

/// Host identifier for tracking which Docker host a container belongs to
pub type HostId = String;

/// Container state as reported by Docker
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContainerState {
    Running,
    Paused,
    Restarting,
    Removing,
    Exited,
    Dead,
    Created,
    Unknown,
}

/// Container health status from Docker health checks
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HealthStatus {
    Healthy,
    Unhealthy,
    Starting,
}

impl FromStr for ContainerState {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let state = match s.to_lowercase().as_str() {
            "running" => ContainerState::Running,
            "paused" => ContainerState::Paused,
            "restarting" => ContainerState::Restarting,
            "removing" => ContainerState::Removing,
            "exited" => ContainerState::Exited,
            "dead" => ContainerState::Dead,
            "created" => ContainerState::Created,
            _ => ContainerState::Unknown,
        };
        Ok(state)
    }
}

impl FromStr for HealthStatus {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s_lower = s.to_lowercase();
        if s_lower.contains("healthy") && !s_lower.contains("unhealthy") {
            Ok(HealthStatus::Healthy)
        } else if s_lower.contains("unhealthy") {
            Ok(HealthStatus::Unhealthy)
        } else if s_lower.contains("starting") && !s_lower.contains("restarting") {
            // "Restarting (1) 5 seconds ago" is a state, not a health status
            Ok(HealthStatus::Starting)
        } else {
            Err(()) // Return error for unknown/no health status
        }
    }
}

/// Container metadata (static information)
#[derive(Clone, Debug)]
pub struct Container {
    pub id: String,
    pub name: String,
    pub state: ContainerState,
    pub health: Option<HealthStatus>, // None if container has no health check configured
    pub created: Option<DateTime<Utc>>, // When the container was created
    pub started: Option<DateTime<Utc>>, // When it last started; backfilled for the initial list
    pub stats: ContainerStats,
    pub host_id: HostId,
    pub dozzle_url: Option<String>,
    pub restart_count: Option<i64>,
    pub compose_project: Option<String>, // Dozzle group, Coolify project, or Compose project
    pub image: Option<String>,           // Image the container was created from, as referenced
    pub ports: Option<String>, // Published ports, preformatted for display ("8080→80, 53→53/udp")
}

/// What the details popup shows, read from one inspect when it opens
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContainerDetails {
    /// Image as referenced when the container was created
    pub image: String,
    /// Entrypoint and arguments, as `docker ps --no-trunc` shows them
    pub command: String,
    pub created: Option<DateTime<Utc>>,
    pub started: Option<DateTime<Utc>>,
    /// When it last stopped; `None` while it has never stopped
    pub finished: Option<DateTime<Utc>>,
    pub exit_code: Option<i64>,
    pub oom_killed: bool,
    /// Docker's error for the last start, e.g. a missing mount source
    pub error: Option<String>,
    /// e.g. "unless-stopped" or "on-failure (max 3)"
    pub restart_policy: String,
    pub restart_count: i64,
    /// Published ports, e.g. "0.0.0.0:8080→80/tcp"
    pub ports: Vec<String>,
    /// e.g. "/srv/data → /data (ro)"
    pub mounts: Vec<String>,
    /// e.g. "bridge 172.17.0.2"
    pub networks: Vec<String>,
    pub label_count: usize,
}

/// Container runtime statistics (updated frequently)
#[derive(Clone, Debug, Default)]
pub struct ContainerStats {
    pub cpu: f64,
    pub memory: f64,
    /// Memory used in bytes
    pub memory_used_bytes: u64,
    /// Memory limit in bytes
    pub memory_limit_bytes: u64,
    /// Network transmit rate in bytes per second
    pub network_tx_bytes_per_sec: f64,
    /// Network receive rate in bytes per second
    pub network_rx_bytes_per_sec: f64,
    /// Disk read rate in bytes per second
    pub disk_read_bytes_per_sec: f64,
    /// Disk write rate in bytes per second
    pub disk_write_bytes_per_sec: f64,
    /// Current number of PIDs (processes/threads) in the container's cgroup
    pub pids_current: u64,
    /// Hard limit on the number of PIDs (0 means no limit)
    pub pids_limit: u64,
}

/// Capacity of a Docker host as reported by `docker info`.
///
/// This is the daemon's view of the machine, so under Docker Desktop or colima
/// it describes the Linux VM rather than the Mac or Windows machine around it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HostInfo {
    /// Number of CPUs available to the daemon
    pub cpus: u32,
    /// Total memory available to the daemon, in bytes
    pub memory_total_bytes: u64,
}

/// Real-time metrics for a whole machine: the one dtop runs on (sampled
/// locally), or an SSH host (read from its `/proc`). Not from the Docker API.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemStats {
    pub hostname: String,
    /// Overall CPU usage across all cores, 0-100
    pub cpu: f64,
    pub cpus: usize,
    pub memory_used_bytes: u64,
    pub memory_total_bytes: u64,
    pub swap_used_bytes: u64,
    pub swap_total_bytes: u64,
    /// Received/transmitted rates summed over all non-loopback interfaces
    pub net_rx_bytes_per_sec: f64,
    pub net_tx_bytes_per_sec: f64,
    /// 1, 5 and 15 minute load averages (all zero on platforms without them)
    pub load_average: [f64; 3],
    pub uptime_secs: u64,
}

/// Unique key for identifying containers across multiple hosts
#[derive(Clone, Debug, Hash, Eq, PartialEq)]
pub struct ContainerKey {
    pub host_id: HostId,
    pub container_id: String,
}

impl ContainerKey {
    pub fn new(host_id: HostId, container_id: String) -> Self {
        Self {
            host_id,
            container_id,
        }
    }
}

#[derive(Debug)]
pub enum AppEvent {
    /// The terminal's answer to a background color query
    TerminalBackground((u8, u8, u8)),
    /// Initial list of containers when app starts for a specific host
    InitialContainerList(HostId, Vec<Container>),
    /// A new container was created/started (host_id is in the Container)
    ContainerCreated(Container),
    /// A container was stopped/destroyed on a specific host
    ContainerDestroyed(ContainerKey),
    /// A container's state changed (e.g., from Running to Exited)
    ContainerStateChanged(ContainerKey, ContainerState),
    /// Stats update for an existing container on a specific host
    ContainerStat(ContainerKey, ContainerStats),
    /// Health status changed for a container
    ContainerHealthChanged(ContainerKey, HealthStatus),
    /// Result of inspecting a container for the details popup
    ContainerDetails(ContainerKey, Result<ContainerDetails, String>),
    /// Restart count and last start time for a container, backfilled after the
    /// initial list is sent. The list API carries neither, so each container is
    /// inspected off the critical path.
    ContainerInspected(ContainerKey, Option<i64>, Option<DateTime<Utc>>),
    /// User requested to quit
    Quit,
    /// Terminal was resized
    Resize,
    /// A keyboard input event - dispatched by AppState based on view state
    KeyInput(crossterm::event::KeyEvent),
    /// Batch of historical logs to prepend (initial load AND pagination)
    /// bool indicates if there are more historical logs available before this batch
    LogBatchPrepend(ContainerKey, Vec<LogEntry>, bool),
    /// New log line received from streaming logs
    LogLine(ContainerKey, LogEntry),
    /// Action is in progress
    ActionInProgress(ContainerKey, ContainerAction),
    /// Action completed successfully
    ActionSuccess(ContainerKey, ContainerAction),
    /// Action failed with error
    ActionError(ContainerKey, ContainerAction, String),
    /// Connection to a Docker host failed
    ConnectionError(HostId, String),
    /// A new Docker host has successfully connected
    HostConnected(crate::docker::connection::DockerHost),
    /// Lost the connection to a Docker host that was previously connected
    /// (e.g. the daemon was restarted). The host is being retried in the background.
    HostDisconnected(HostId),
    /// A previously disconnected Docker host became reachable again
    HostReconnected(HostId),
    /// Capacity of a Docker host, fetched whenever it (re)connects
    HostInfo(HostId, HostInfo),
    /// A new sample of the local machine's metrics
    SystemStats(SystemStats),
    /// A new sample of an SSH host's own metrics, read from its `/proc`
    RemoteSystemStats(HostId, SystemStats),
}

pub type EventSender = mpsc::Sender<AppEvent>;

/// Action to take after processing an event
#[derive(Clone, Debug, PartialEq)]
pub enum RenderAction {
    /// Don't render
    None,
    /// Normal render
    Render,
    /// Start a shell session for a container
    StartShell(ContainerKey),
}

/// Current view state of the application
#[derive(Clone, Debug, PartialEq)]
pub enum ViewState {
    /// Viewing the container list
    ContainerList,
    /// Viewing logs for a specific container
    LogView(ContainerKey),
    /// Viewing action menu for a specific container
    ActionMenu(ContainerKey),
    /// Viewing action menu for every marked container
    BulkActionMenu,
    /// Details popup for a specific container, opened from its action menu
    Details(ContainerKey),
    /// Search mode active (editing search query)
    SearchMode,
    /// Column selector popup
    ColumnSelector,
    /// Sort selector popup
    SortSelector,
}

/// Available actions for containers
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerAction {
    Start,
    Stop,
    Restart,
    Pause,
    Unpause,
    Remove,
    Shell,
    Details,
    CopyId,
}

impl ContainerAction {
    /// Returns the display name for this action
    pub fn display_name(self) -> &'static str {
        match self {
            ContainerAction::Start => "Start",
            ContainerAction::Stop => "Stop",
            ContainerAction::Restart => "Restart",
            ContainerAction::Pause => "Pause",
            ContainerAction::Unpause => "Unpause",
            ContainerAction::Remove => "Remove",
            ContainerAction::Shell => "Shell",
            ContainerAction::Details => "Details",
            ContainerAction::CopyId => "Copy ID",
        }
    }

    /// Progress and result wording for notifications, e.g. ("Stopping", "Stopped")
    pub fn progress_words(self) -> (&'static str, &'static str) {
        match self {
            ContainerAction::Start => ("Starting", "Started"),
            ContainerAction::Stop => ("Stopping", "Stopped"),
            ContainerAction::Restart => ("Restarting", "Restarted"),
            ContainerAction::Pause => ("Pausing", "Paused"),
            ContainerAction::Unpause => ("Unpausing", "Unpaused"),
            ContainerAction::Remove => ("Removing", "Removed"),
            // Not reported: shells run through `RenderAction::StartShell`, not
            // the ActionInProgress/Success events. Kept so the match is total.
            ContainerAction::Shell => ("Opening shell in", "Closed shell in"),
            // Not reported either: details open a popup and the ID goes
            // straight to the clipboard, neither is a background action
            ContainerAction::Details | ContainerAction::CopyId => ("Inspecting", "Inspected"),
        }
    }

    /// Returns all available actions for a given container state. Details and
    /// Copy ID are offered in every state, last, since they only read.
    pub fn available_for_state(state: &ContainerState) -> Vec<ContainerAction> {
        let mut actions = match state {
            ContainerState::Running => vec![
                ContainerAction::Shell,
                ContainerAction::Stop,
                ContainerAction::Restart,
                ContainerAction::Pause,
                ContainerAction::Remove,
            ],
            ContainerState::Paused => vec![
                ContainerAction::Unpause,
                ContainerAction::Stop,
                ContainerAction::Remove,
            ],
            ContainerState::Exited | ContainerState::Created | ContainerState::Dead => {
                vec![ContainerAction::Start, ContainerAction::Remove]
            }
            ContainerState::Restarting | ContainerState::Removing => vec![],
            ContainerState::Unknown => vec![],
        };
        actions.push(ContainerAction::Details);
        actions.push(ContainerAction::CopyId);
        actions
    }

    /// Actions offered for several containers at once: those that at least one
    /// of the given states supports. Shell is left out, since it can only open
    /// one container. Each action is then run only on the containers it suits.
    pub fn available_for_states<'a>(
        states: impl IntoIterator<Item = &'a ContainerState>,
    ) -> Vec<ContainerAction> {
        const BULK: [ContainerAction; 6] = [
            ContainerAction::Start,
            ContainerAction::Stop,
            ContainerAction::Restart,
            ContainerAction::Pause,
            ContainerAction::Unpause,
            ContainerAction::Remove,
        ];
        let mut supported = [false; BULK.len()];
        for state in states {
            let available = Self::available_for_state(state);
            for (i, action) in BULK.iter().enumerate() {
                supported[i] |= available.contains(action);
            }
        }
        BULK.into_iter()
            .zip(supported)
            .filter_map(|(action, ok)| ok.then_some(action))
            .collect()
    }
}

/// Sort direction
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SortDirection {
    Ascending,
    Descending,
}

impl SortDirection {
    /// Toggles the sort direction
    pub fn toggle(self) -> Self {
        match self {
            SortDirection::Ascending => SortDirection::Descending,
            SortDirection::Descending => SortDirection::Ascending,
        }
    }

    /// Returns the display symbol for this direction
    pub fn symbol(self) -> &'static str {
        match self {
            SortDirection::Ascending => "▲",
            SortDirection::Descending => "▼",
        }
    }
}

/// Combined sort state (field + direction)
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SortState {
    pub field: Column,
    pub direction: SortDirection,
}

impl SortState {
    /// Creates a new SortState with the default direction for the field
    pub fn new(field: Column) -> Self {
        Self {
            field,
            direction: field.default_sort_direction(),
        }
    }

    /// Creates a new SortState with an optional explicit direction.
    /// If direction is None, uses the field's default direction.
    pub fn new_with_direction(field: Column, direction: Option<SortDirection>) -> Self {
        Self {
            field,
            direction: direction.unwrap_or_else(|| field.default_sort_direction()),
        }
    }
}

impl Default for SortState {
    fn default() -> Self {
        Self::new(Column::Uptime)
    }
}

/// Log state for the currently viewed container
#[derive(Debug)]
pub struct LogState {
    /// Which container these logs are for
    pub container_key: ContainerKey,

    /// Raw log entries with timestamps (used for progress calculation)
    pub log_entries: Vec<crate::docker::logs::LogEntry>,

    /// Pre-formatted lines for rendering (cached to avoid reformatting every frame)
    pub formatted_lines: Vec<Line<'static>>,

    /// Wrapped rows each formatted line takes, so scrolling doesn't re-wrap
    /// every line on every frame. Only meaningful while `rows_cache` is set.
    line_rows: Vec<usize>,

    /// (viewport width `line_rows` is for, their sum); None after a prepend or reset
    rows_cache: Option<(usize, usize)>,

    /// Current scroll offset in visual lines (not entry count)
    pub scroll_offset: usize,

    /// Handle to the log streaming task (for cancellation)
    pub stream_handle: Option<tokio::task::JoinHandle<()>>,

    /// Handle to the running older-logs fetch, so a batch for a closed view
    /// can't land as a reopened view's initial load
    pub older_logs_handle: Option<tokio::task::JoinHandle<()>>,

    /// Timestamp of the oldest log currently loaded (for pagination cursor)
    pub oldest_timestamp: Option<DateTime<Utc>>,

    /// Timestamp of the newest log (for progress bar calculation)
    pub newest_timestamp: Option<DateTime<Utc>>,

    /// Whether there are more logs to fetch before oldest_timestamp
    pub has_more_history: bool,

    /// Timestamp when the container was created (for progress bar calculation)
    pub container_created_at: Option<DateTime<Utc>>,

    /// Track if we're currently fetching older logs (prevent duplicate requests)
    pub fetching_older: bool,

    /// Whether lines lead with dtop's timestamp; change it with `set_show_timestamps`
    show_timestamps: bool,

    /// The `/` search, while one is typed or applied
    pub search: Option<crate::core::log_search::LogSearch>,
}

/// Most log entries kept; older ones are dropped and fetched again by scrolling up
const MAX_LOG_ENTRIES: usize = 50_000;
/// Entries allowed past the cap before a trim, so the trim (a memmove of every
/// entry) runs once per this many lines rather than on every line
const LOG_TRIM_SLACK: usize = 5_000;

impl Drop for LogState {
    /// Leaving or replacing the log view stops its tasks
    fn drop(&mut self) {
        for handle in [self.stream_handle.take(), self.older_logs_handle.take()]
            .into_iter()
            .flatten()
        {
            handle.abort();
        }
    }
}

impl LogState {
    /// Create a new LogState for a container
    pub fn new(container_key: ContainerKey, container_created_at: Option<DateTime<Utc>>) -> Self {
        Self {
            container_key,
            log_entries: Vec::new(),
            formatted_lines: Vec::new(),
            line_rows: Vec::new(),
            rows_cache: None,
            scroll_offset: 0,
            stream_handle: None,
            older_logs_handle: None,
            oldest_timestamp: None,
            newest_timestamp: None,
            has_more_history: false,
            container_created_at,
            fetching_older: false,
            show_timestamps: true,
            search: None,
        }
    }

    /// Shows or hides dtop's timestamp on every line, reformatting the loaded ones.
    pub fn set_show_timestamps(&mut self, show: bool) {
        if self.show_timestamps == show {
            return;
        }
        self.show_timestamps = show;
        self.reformat();
    }

    /// Set log entries and rebuild the formatted lines cache.
    /// Used in tests and when bulk-replacing entries.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_entries(&mut self, entries: Vec<crate::docker::logs::LogEntry>) {
        self.log_entries = entries;
        self.reformat();
    }

    /// Applies changed log colors to the loaded lines
    pub fn restyle(&mut self) {
        self.log_entries
            .iter_mut()
            .for_each(|entry| entry.restyle());
        self.reformat();
    }

    fn reformat(&mut self) {
        self.formatted_lines = self.format_entries(&self.log_entries);
        self.rows_cache = None;
    }

    fn format_entries(&self, entries: &[crate::docker::logs::LogEntry]) -> Vec<Line<'static>> {
        let mut previous = None;
        entries
            .iter()
            .map(|entry| {
                let line = entry.format(self.show_timestamps, entry.repeats(previous));
                previous = Some(entry);
                line
            })
            .collect()
    }

    /// Columns wrapped rows are indented by at `width`, so they hang under the
    /// message instead of the timestamp. Zero when timestamps are hidden (the
    /// line is shown as printed) or the view is too narrow to give up the columns.
    pub fn wrap_indent(&self, width: usize) -> usize {
        use crate::docker::logs::TIMESTAMP_COLUMNS;
        if self.show_timestamps && width >= 3 * TIMESTAMP_COLUMNS {
            TIMESTAMP_COLUMNS
        } else {
            0
        }
    }

    /// Append a streamed entry, keeping the formatted line and row caches in step.
    pub fn push_entry(&mut self, entry: crate::docker::logs::LogEntry) {
        let repeats = entry.repeats(self.log_entries.last());
        let line = entry.format(self.show_timestamps, repeats);
        if let Some(search) = &mut self.search
            && !search.editing
            && crate::core::log_search::matches(&line, &search.needle())
        {
            search.new_matches += 1;
        }
        if let Some((width, total)) = self.rows_cache {
            let rows = wrapped_rows(&line, width, self.wrap_indent(width));
            self.line_rows.push(rows);
            self.rows_cache = Some((width, total + rows));
        }
        self.formatted_lines.push(line);
        self.log_entries.push(entry);
        self.trim_oldest();
    }

    /// Drops the oldest entries once past `MAX_LOG_ENTRIES`, keeping every
    /// index and row count in step so a scrolled-up view stays on its lines.
    fn trim_oldest(&mut self) {
        // A fetch in flight was cut from the old cursor: its batch would land
        // in front of the kept lines and lose the ones dropped in between
        if self.log_entries.len() <= MAX_LOG_ENTRIES + LOG_TRIM_SLACK || self.fetching_older {
            return;
        }
        // Without row counts the scroll can't be kept; the next draw measures them
        let Some((width, total)) = self.rows_cache else {
            return;
        };
        let n = self.log_entries.len() - MAX_LOG_ENTRIES;
        let rows: usize = self.line_rows.drain(..n).sum();
        self.rows_cache = Some((width, total - rows));
        self.scroll_offset = self.scroll_offset.saturating_sub(rows);
        self.log_entries.drain(..n);
        self.formatted_lines.drain(..n);
        // The new first line has no line above to repeat
        self.formatted_lines[0] = self.log_entries[0].format(self.show_timestamps, false);
        if let Some(search) = &mut self.search {
            search.current = search.current.and_then(|current| current.checked_sub(n));
        }
        // The dropped lines can be fetched again by scrolling up
        self.oldest_timestamp = Some(self.log_entries[0].timestamp);
        self.has_more_history = true;
    }

    /// Insert older entries before the loaded ones. Returns how many wrapped rows
    /// they occupy at `width`, so the caller can keep the scroll position.
    pub fn prepend_entries(
        &mut self,
        mut entries: Vec<crate::docker::logs::LogEntry>,
        width: usize,
    ) -> usize {
        let mut lines = self.format_entries(&entries);
        let indent = self.wrap_indent(width);
        let rows = lines
            .iter()
            .map(|line| wrapped_rows(line, width, indent))
            .sum();

        // The line that was first may now repeat the timestamp above it
        if let Some(first) = self.log_entries.first()
            && first.repeats(entries.last())
        {
            self.formatted_lines[0] = first.format(self.show_timestamps, true);
        }

        // Entry indexes shift by the size of the batch
        if let Some(current) = self.search.as_mut().and_then(|s| s.current.as_mut()) {
            *current += entries.len();
        }

        entries.append(&mut self.log_entries);
        self.log_entries = entries;
        lines.append(&mut self.formatted_lines);
        self.formatted_lines = lines;
        self.rows_cache = None;

        rows
    }

    /// Total wrapped rows of all loaded lines at `width`. Recomputed only when the
    /// width changes or older lines were prepended; streamed lines update it in place.
    pub fn total_rows(&mut self, width: usize) -> usize {
        match self.rows_cache {
            Some((cached_width, total)) if cached_width == width => total,
            _ => {
                let indent = self.wrap_indent(width);
                self.line_rows.clear();
                self.line_rows.extend(
                    self.formatted_lines
                        .iter()
                        .map(|line| wrapped_rows(line, width, indent)),
                );
                let total = self.line_rows.iter().sum();
                self.rows_cache = Some((width, total));
                total
            }
        }
    }

    /// The entry a search jump should land on: the nearest match after
    /// (`forward`) or before the last one jumped to. Without one, the newest
    /// match, since the view starts at the bottom.
    pub fn find_match(&self, forward: bool) -> Option<usize> {
        let search = self.search.as_ref()?;
        let needle = search.needle();
        let hit = |i: &usize| crate::core::log_search::matches(&self.formatted_lines[*i], &needle);
        let count = self.formatted_lines.len();
        match search.current {
            Some(current) if forward => (current + 1..count).find(hit),
            Some(current) => (0..current.min(count)).rev().find(hit),
            None => (0..count).rev().find(hit),
        }
    }

    /// The entries with at least one wrapped row inside `rows`, at the width
    /// last given to `total_rows`
    pub fn entries_in_rows(&self, rows: std::ops::Range<usize>) -> std::ops::Range<usize> {
        let mut above = 0;
        let mut first = None;
        let mut end = 0;
        for (index, &count) in self.line_rows.iter().enumerate() {
            if above >= rows.end {
                break;
            }
            if above + count > rows.start {
                first.get_or_insert(index);
                end = index + 1;
            }
            above += count;
        }
        first.unwrap_or(0)..end
    }

    /// Wrapped rows above entry `index`, at the width last given to `total_rows`
    pub fn rows_before(&self, index: usize) -> usize {
        self.line_rows.iter().take(index).sum()
    }

    /// Wrapped rows per formatted line, at the width last given to `total_rows`
    pub fn line_rows(&self) -> &[usize] {
        &self.line_rows
    }

    /// Calculate what percentage of log history the current visible page represents.
    /// Takes the entry index of the topmost visible log entry.
    /// 0% = viewing logs from container creation time (top), 100% = viewing current/newest logs (bottom)
    /// Returns None if we can't calculate (missing timestamps)
    pub fn calculate_progress(&self, visible_entry_index: usize) -> Option<f64> {
        let container_created = self.container_created_at?;
        let newest_loaded = self.newest_timestamp?;

        // Get the timestamp of the currently visible log entry
        let visible_timestamp = if visible_entry_index < self.log_entries.len() {
            self.log_entries[visible_entry_index].timestamp
        } else if !self.log_entries.is_empty() {
            // If index is out of range, use the last entry
            self.log_entries.last()?.timestamp
        } else {
            return None;
        };

        // Calculate time range from container creation to newest log
        let total_duration = (newest_loaded - container_created).num_seconds() as f64;

        // Avoid division by zero
        if total_duration <= 0.0 {
            return Some(100.0);
        }

        // Calculate how far the visible timestamp is from container creation
        let visible_offset = (visible_timestamp - container_created).num_seconds() as f64;

        // Percentage: how far through the log history we are
        // 0% = at container creation (visible_timestamp = container_created)
        // 100% = at newest logs (visible_timestamp = newest_loaded)
        let percentage = (visible_offset / total_duration) * 100.0;

        Some(percentage.clamp(0.0, 100.0))
    }
}

/// Available columns in the container list
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Column {
    Status,
    Name,
    Id,
    Host,
    Compose,
    Image,
    Ports,
    Cpu,
    Memory,
    Pids,
    NetTx,
    NetRx,
    DiskRead,
    DiskWrite,
    Uptime,
    Created,
    Restarts,
}

impl Column {
    pub fn label(self) -> &'static str {
        match self {
            Column::Status => "Status Icon",
            Column::Name => "Name",
            Column::Id => "ID",
            Column::Host => "Host",
            Column::Compose => "Compose",
            Column::Image => "Image",
            Column::Ports => "Ports",
            Column::Cpu => "CPU %",
            Column::Memory => "Memory %",
            Column::Pids => "PIDs",
            Column::NetTx => "Net TX",
            Column::NetRx => "Net RX",
            Column::DiskRead => "Disk R",
            Column::DiskWrite => "Disk W",
            Column::Uptime => "Uptime",
            Column::Created => "Created",
            Column::Restarts => "Restarts",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Column::Status => "status",
            Column::Name => "name",
            Column::Id => "id",
            Column::Host => "host",
            Column::Compose => "compose",
            Column::Image => "image",
            Column::Ports => "ports",
            Column::Cpu => "cpu",
            Column::Memory => "memory",
            Column::Pids => "pids",
            Column::NetTx => "net_tx",
            Column::NetRx => "net_rx",
            Column::DiskRead => "disk_read",
            Column::DiskWrite => "disk_write",
            Column::Uptime => "uptime",
            Column::Created => "created",
            Column::Restarts => "restarts",
        }
    }

    pub fn from_id(id: &str) -> Option<Column> {
        match id {
            "status" => Some(Column::Status),
            "name" => Some(Column::Name),
            "id" => Some(Column::Id),
            "host" => Some(Column::Host),
            "compose" => Some(Column::Compose),
            "image" => Some(Column::Image),
            "ports" => Some(Column::Ports),
            "cpu" => Some(Column::Cpu),
            "memory" => Some(Column::Memory),
            "pids" => Some(Column::Pids),
            "net_tx" => Some(Column::NetTx),
            "net_rx" => Some(Column::NetRx),
            "disk_read" => Some(Column::DiskRead),
            "disk_write" => Some(Column::DiskWrite),
            "uptime" => Some(Column::Uptime),
            "created" => Some(Column::Created),
            "restarts" => Some(Column::Restarts),
            _ => None,
        }
    }

    pub fn all_default() -> Vec<Column> {
        vec![
            Column::Id,
            Column::Status,
            Column::Name,
            Column::Host,
            Column::Compose,
            Column::Image,
            Column::Ports,
            Column::Cpu,
            Column::Memory,
            Column::Pids,
            Column::NetTx,
            Column::NetRx,
            Column::DiskRead,
            Column::DiskWrite,
            Column::Uptime,
            Column::Created,
            Column::Restarts,
        ]
    }

    /// Returns whether this column is visible by default
    pub fn default_visible(self) -> bool {
        !matches!(
            self,
            Column::Restarts
                | Column::Created
                | Column::Compose
                | Column::Image
                | Column::Ports
                | Column::DiskRead
                | Column::DiskWrite
                | Column::Pids
        )
    }

    /// Returns the default sort direction when sorting by this column
    pub fn default_sort_direction(self) -> SortDirection {
        match self {
            Column::Name
            | Column::Id
            | Column::Host
            | Column::Compose
            | Column::Image
            | Column::Ports
            | Column::Status => SortDirection::Ascending,
            Column::Uptime
            | Column::Created
            | Column::Cpu
            | Column::Memory
            | Column::Pids
            | Column::NetTx
            | Column::NetRx
            | Column::DiskRead
            | Column::DiskWrite
            | Column::Restarts => SortDirection::Descending,
        }
    }

    /// Parses a sort field string (case-insensitive, with short aliases for backwards compat)
    pub fn from_sort_str(s: &str) -> Option<Column> {
        match s.to_lowercase().as_str() {
            "u" => Some(Column::Uptime),
            "n" => Some(Column::Name),
            "c" => Some(Column::Cpu),
            "m" | "mem" => Some(Column::Memory),
            other => Column::from_id(other),
        }
    }

    /// Sort-friendly label for the sort selector popup
    pub fn sort_label(self) -> &'static str {
        match self {
            Column::Status => "Status",
            Column::Name => "Name",
            Column::Id => "ID",
            Column::Host => "Host",
            Column::Compose => "Compose",
            Column::Image => "Image",
            Column::Ports => "Ports",
            Column::Cpu => "CPU",
            Column::Memory => "Memory",
            Column::Pids => "PIDs",
            Column::NetTx => "Net TX",
            Column::NetRx => "Net RX",
            Column::DiskRead => "Disk Read",
            Column::DiskWrite => "Disk Write",
            Column::Uptime => "Uptime",
            Column::Created => "Created",
            Column::Restarts => "Restarts",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ColumnConfig {
    pub columns: Vec<(Column, bool)>,
}

impl Default for ColumnConfig {
    fn default() -> Self {
        Self {
            columns: Column::all_default()
                .into_iter()
                .map(|c| (c, c.default_visible()))
                .collect(),
        }
    }
}

impl ColumnConfig {
    pub fn visible_columns(&self) -> Vec<Column> {
        self.columns
            .iter()
            .filter(|(_, visible)| *visible)
            .map(|(col, _)| *col)
            .collect()
    }

    pub fn toggle(&mut self, index: usize) {
        if let Some((col, visible)) = self.columns.get_mut(index)
            && *col != Column::Name
        {
            *visible = !*visible;
        }
    }

    pub fn move_up(&mut self, index: usize) {
        if index > 0 && index < self.columns.len() {
            self.columns.swap(index, index - 1);
        }
    }

    pub fn move_down(&mut self, index: usize) {
        if index + 1 < self.columns.len() {
            self.columns.swap(index, index + 1);
        }
    }

    pub fn from_config_strings(strings: &[String]) -> Self {
        let mut result: Vec<(Column, bool)> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for s in strings {
            if let Some(col) = Column::from_id(s)
                && seen.insert(col)
            {
                result.push((col, true));
            }
        }
        for col in Column::all_default() {
            if !seen.contains(&col) {
                // Columns explicitly listed in config are visible;
                // unlisted columns use their default visibility
                result.push((col, false));
            }
        }
        Self { columns: result }
    }

    pub fn to_config_strings(&self) -> Vec<String> {
        self.columns
            .iter()
            .filter(|(_, visible)| *visible)
            .map(|(col, _)| col.id().to_string())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_column_default_sort_direction() {
        assert_eq!(
            Column::Uptime.default_sort_direction(),
            SortDirection::Descending
        );
        assert_eq!(
            Column::Name.default_sort_direction(),
            SortDirection::Ascending
        );
        assert_eq!(
            Column::Cpu.default_sort_direction(),
            SortDirection::Descending
        );
        assert_eq!(
            Column::Memory.default_sort_direction(),
            SortDirection::Descending
        );
        assert_eq!(
            Column::Pids.default_sort_direction(),
            SortDirection::Descending
        );
        assert_eq!(
            Column::NetTx.default_sort_direction(),
            SortDirection::Descending
        );
        assert_eq!(
            Column::NetRx.default_sort_direction(),
            SortDirection::Descending
        );
        assert_eq!(
            Column::DiskRead.default_sort_direction(),
            SortDirection::Descending
        );
        assert_eq!(
            Column::DiskWrite.default_sort_direction(),
            SortDirection::Descending
        );
        assert_eq!(
            Column::Id.default_sort_direction(),
            SortDirection::Ascending
        );
        assert_eq!(
            Column::Host.default_sort_direction(),
            SortDirection::Ascending
        );
        assert_eq!(
            Column::Restarts.default_sort_direction(),
            SortDirection::Descending
        );
    }

    #[test]
    fn test_sort_state_new() {
        let state = SortState::new(Column::Name);
        assert_eq!(state.field, Column::Name);
        assert_eq!(state.direction, SortDirection::Ascending);

        let state = SortState::new(Column::Cpu);
        assert_eq!(state.field, Column::Cpu);
        assert_eq!(state.direction, SortDirection::Descending);
    }

    #[test]
    fn test_column_label() {
        assert_eq!(Column::Status.label(), "Status Icon");
        assert_eq!(Column::Name.label(), "Name");
        assert_eq!(Column::Id.label(), "ID");
        assert_eq!(Column::Host.label(), "Host");
        assert_eq!(Column::Cpu.label(), "CPU %");
        assert_eq!(Column::Memory.label(), "Memory %");
        assert_eq!(Column::Pids.label(), "PIDs");
        assert_eq!(Column::NetTx.label(), "Net TX");
        assert_eq!(Column::NetRx.label(), "Net RX");
        assert_eq!(Column::DiskRead.label(), "Disk R");
        assert_eq!(Column::DiskWrite.label(), "Disk W");
        assert_eq!(Column::Uptime.label(), "Uptime");
        assert_eq!(Column::Created.label(), "Created");
        assert_eq!(Column::Restarts.label(), "Restarts");
        assert_eq!(Column::Image.label(), "Image");
        assert_eq!(Column::Ports.label(), "Ports");
    }

    #[test]
    fn test_column_config_default_all_visible() {
        let config = ColumnConfig::default();
        assert_eq!(config.columns.len(), 17);
        // All columns except Restarts, Created, Compose, Image, Ports, DiskRead, DiskWrite, Pids should be visible by default
        for (col, visible) in &config.columns {
            assert_eq!(*visible, col.default_visible());
        }
    }

    #[test]
    fn test_column_config_visible_columns() {
        let mut config = ColumnConfig::default();
        let id_idx = config
            .columns
            .iter()
            .position(|(c, _)| *c == Column::Id)
            .unwrap();
        config.columns[id_idx] = (Column::Id, false);
        let visible = config.visible_columns();
        assert!(!visible.contains(&Column::Id));
        // Default has 9 visible (Restarts, Created, Compose, Image, Ports, DiskRead, DiskWrite, Pids hidden), minus Id = 8
        assert_eq!(visible.len(), 8);
    }

    #[test]
    fn test_column_config_toggle() {
        let mut config = ColumnConfig::default();
        let id_idx = config
            .columns
            .iter()
            .position(|(c, _)| *c == Column::Id)
            .unwrap();
        config.toggle(id_idx);
        assert!(!config.columns[id_idx].1);
        config.toggle(id_idx);
        assert!(config.columns[id_idx].1);
    }

    #[test]
    fn test_column_config_toggle_name_is_noop() {
        let mut config = ColumnConfig::default();
        let name_idx = config
            .columns
            .iter()
            .position(|(c, _)| *c == Column::Name)
            .unwrap();
        config.toggle(name_idx);
        assert!(config.columns[name_idx].1);
    }

    #[test]
    fn test_column_config_move_up() {
        let mut config = ColumnConfig::default();
        // Default order: Id, Status, Name, ...
        // After move_up(2): Id, Name, Status, ...
        config.move_up(2);
        assert_eq!(config.columns[1].0, Column::Name);
        assert_eq!(config.columns[2].0, Column::Status);
    }

    #[test]
    fn test_column_config_move_up_at_zero_is_noop() {
        let mut config = ColumnConfig::default();
        let first = config.columns[0].0;
        config.move_up(0);
        assert_eq!(config.columns[0].0, first);
    }

    #[test]
    fn test_column_config_move_down() {
        let mut config = ColumnConfig::default();
        let col_at_0 = config.columns[0].0;
        config.move_down(0);
        assert_eq!(config.columns[1].0, col_at_0);
    }

    #[test]
    fn test_column_config_move_down_at_end_is_noop() {
        let mut config = ColumnConfig::default();
        let last_idx = config.columns.len() - 1;
        let last = config.columns[last_idx].0;
        config.move_down(last_idx);
        assert_eq!(config.columns[last_idx].0, last);
    }

    #[test]
    fn test_column_config_equality() {
        let config1 = ColumnConfig::default();
        let mut config2 = ColumnConfig::default();
        assert_eq!(config1, config2);
        let id_idx = config2
            .columns
            .iter()
            .position(|(c, _)| *c == Column::Id)
            .unwrap();
        config2.toggle(id_idx);
        assert_ne!(config1, config2);
    }

    #[test]
    fn test_column_config_from_config_strings() {
        let strings = vec!["status".to_string(), "name".to_string(), "cpu".to_string()];
        let config = ColumnConfig::from_config_strings(&strings);
        let visible = config.visible_columns();
        assert_eq!(visible, vec![Column::Status, Column::Name, Column::Cpu]);
        assert_eq!(config.columns.len(), 17);
    }

    #[test]
    fn test_column_config_to_config_strings() {
        let mut config = ColumnConfig::default();
        let id_idx = config
            .columns
            .iter()
            .position(|(c, _)| *c == Column::Id)
            .unwrap();
        config.toggle(id_idx);
        let strings = config.to_config_strings();
        assert!(!strings.contains(&"id".to_string()));
        assert!(strings.contains(&"name".to_string()));
    }

    #[test]
    fn test_column_config_id() {
        assert_eq!(Column::Status.id(), "status");
        assert_eq!(Column::Name.id(), "name");
        assert_eq!(Column::Id.id(), "id");
        assert_eq!(Column::Host.id(), "host");
        assert_eq!(Column::Cpu.id(), "cpu");
        assert_eq!(Column::Memory.id(), "memory");
        assert_eq!(Column::Pids.id(), "pids");
        assert_eq!(Column::NetTx.id(), "net_tx");
        assert_eq!(Column::NetRx.id(), "net_rx");
        assert_eq!(Column::DiskRead.id(), "disk_read");
        assert_eq!(Column::DiskWrite.id(), "disk_write");
        assert_eq!(Column::Uptime.id(), "uptime");
        assert_eq!(Column::Created.id(), "created");
        assert_eq!(Column::Restarts.id(), "restarts");
        assert_eq!(Column::Image.id(), "image");
        assert_eq!(Column::Ports.id(), "ports");
    }

    #[test]
    fn test_column_from_id() {
        assert_eq!(Column::from_id("status"), Some(Column::Status));
        assert_eq!(Column::from_id("name"), Some(Column::Name));
        assert_eq!(Column::from_id("id"), Some(Column::Id));
        assert_eq!(Column::from_id("host"), Some(Column::Host));
        assert_eq!(Column::from_id("cpu"), Some(Column::Cpu));
        assert_eq!(Column::from_id("memory"), Some(Column::Memory));
        assert_eq!(Column::from_id("pids"), Some(Column::Pids));
        assert_eq!(Column::from_id("net_tx"), Some(Column::NetTx));
        assert_eq!(Column::from_id("net_rx"), Some(Column::NetRx));
        assert_eq!(Column::from_id("disk_read"), Some(Column::DiskRead));
        assert_eq!(Column::from_id("disk_write"), Some(Column::DiskWrite));
        assert_eq!(Column::from_id("uptime"), Some(Column::Uptime));
        assert_eq!(Column::from_id("created"), Some(Column::Created));
        assert_eq!(Column::from_id("restarts"), Some(Column::Restarts));
        assert_eq!(Column::from_id("image"), Some(Column::Image));
        assert_eq!(Column::from_id("ports"), Some(Column::Ports));
        assert_eq!(Column::from_id("invalid"), None);
    }

    /// A timestamp is dimmed when the line above shows the same one, however
    /// the two lines arrived
    #[test]
    fn test_log_state_dims_repeated_timestamps() {
        use crate::docker::logs::LogEntry;
        use ratatui::style::Color;
        let entry =
            |second: u32| LogEntry::parse(&format!("2025-10-29T10:15:{second:02}Z x")).unwrap();
        let dimmed = |state: &LogState| -> Vec<bool> {
            state
                .formatted_lines
                .iter()
                .map(|line| line.spans[0].style.fg == Some(Color::DarkGray))
                .collect()
        };

        let mut state = LogState::new(ContainerKey::new("local".into(), "abc".into()), None);
        state.set_entries(vec![entry(30), entry(30), entry(31)]);
        assert_eq!(dimmed(&state), [false, true, false]);

        state.push_entry(entry(31));
        state.push_entry(entry(32));
        assert_eq!(dimmed(&state), [false, true, false, true, false]);

        // The line that was first now repeats the one prepended above it
        state.prepend_entries(vec![entry(29), entry(30)], 80);
        assert_eq!(
            dimmed(&state),
            [false, false, true, true, false, true, false]
        );
    }

    #[test]
    fn test_log_state_total_rows_tracks_pushes_and_prepends() {
        use crate::docker::logs::LogEntry;
        // The timestamp prefix is part of each formatted line, so build the
        // expected total from the same widths the cache sees
        let entry = |msg: &str| LogEntry::parse(&format!("2025-10-29T10:15:30Z {msg}")).unwrap();
        let recount = |state: &LogState, width: usize| -> usize {
            state
                .formatted_lines
                .iter()
                .map(|l| wrapped_rows(l, width, state.wrap_indent(width)))
                .sum()
        };

        let mut state = LogState::new(ContainerKey::new("local".into(), "abc".into()), None);
        state.set_entries(vec![entry("short"), entry(&"x".repeat(100))]);
        assert_eq!(state.total_rows(40), recount(&state, 40));

        // Streamed lines update the cached total in place
        state.push_entry(entry(&"y".repeat(75)));
        assert_eq!(state.total_rows(40), recount(&state, 40));

        // A width change recomputes
        assert_eq!(state.total_rows(25), recount(&state, 25));

        // Prepending invalidates, and reports the rows it added
        let before = state.total_rows(25);
        let added = state.prepend_entries(vec![entry(&"z".repeat(60))], 25);
        assert_eq!(state.total_rows(25), before + added);
        assert_eq!(state.total_rows(25), recount(&state, 25));
        assert_eq!(state.line_rows().len(), state.formatted_lines.len());
        assert_eq!(state.log_entries.len(), state.formatted_lines.len());
    }

    /// Past the cap the oldest lines go, and every index into them follows
    #[test]
    fn test_log_state_trims_oldest_entries_in_step() {
        use crate::core::log_search::LogSearch;
        use crate::docker::logs::LogEntry;
        let entry = |i: usize| LogEntry::parse(&format!("2025-10-29T10:15:30Z line {i}")).unwrap();

        let mut state = LogState::new(ContainerKey::new("local".into(), "abc".into()), None);
        state.total_rows(80);
        for i in 0..MAX_LOG_ENTRIES + LOG_TRIM_SLACK {
            state.push_entry(entry(i));
        }
        // Scrolled up to line 52_000, with a search on line 53_000
        state.scroll_offset = 52_000;
        state.search = Some(LogSearch {
            current: Some(53_000),
            ..Default::default()
        });

        state.push_entry(entry(MAX_LOG_ENTRIES + LOG_TRIM_SLACK));
        let dropped = LOG_TRIM_SLACK + 1;
        assert_eq!(state.log_entries.len(), MAX_LOG_ENTRIES);
        assert_eq!(state.formatted_lines.len(), MAX_LOG_ENTRIES);
        assert_eq!(state.line_rows().len(), MAX_LOG_ENTRIES);
        assert_eq!(state.total_rows(80), MAX_LOG_ENTRIES);
        assert_eq!(state.scroll_offset, 52_000 - dropped);
        assert_eq!(
            state.search.as_ref().unwrap().current,
            Some(53_000 - dropped)
        );
        let first: String = state.formatted_lines[0]
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(first.ends_with(&format!("line {dropped}")), "{first}");
        // Not dimmed, though it shares its second with the dropped line above
        assert_ne!(
            state.formatted_lines[0].spans[0].style,
            state.formatted_lines[1].spans[0].style
        );
        assert!(state.has_more_history);
        assert_eq!(state.oldest_timestamp, Some(state.log_entries[0].timestamp));

        // While an older-logs fetch is in flight nothing is dropped: its batch
        // was cut from the old cursor and would land in front of the kept lines
        state.fetching_older = true;
        for i in 0..=LOG_TRIM_SLACK {
            state.push_entry(entry(i));
        }
        assert_eq!(
            state.log_entries.len(),
            MAX_LOG_ENTRIES + LOG_TRIM_SLACK + 1
        );
    }
}
