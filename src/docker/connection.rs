use bollard::query_parameters::{EventsOptions, InspectContainerOptions, ListContainersOptions};
use bollard::{API_DEFAULT_VERSION, Docker};
use chrono::{DateTime, Utc};
use futures_util::stream::StreamExt;
use std::collections::HashMap;
use std::fmt::Write;
use std::time::Duration;

use crate::core::types::{
    AppEvent, Container, ContainerKey, ContainerState, ContainerStats, EventSender, HostId,
    HostInfo,
};
use crate::docker::ssh::SshRunner;
use crate::docker::stats::stream_container_stats;

/// Docker container IDs are 64-char hex strings; like the Docker CLI we track
/// and display only the first 12 characters.
const SHORT_ID_LEN: usize = 12;

/// When the container last started. Docker reports a container that never
/// started as the zero time, `0001-01-01T00:00:00Z`.
pub(crate) fn started_at(
    inspect: &bollard::models::ContainerInspectResponse,
) -> Option<DateTime<Utc>> {
    let started = inspect.state.as_ref()?.started_at.as_ref()?;
    DateTime::parse_from_rfc3339(started)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
        .filter(|dt| dt.timestamp() > 0)
}

/// Returns the first [`SHORT_ID_LEN`] characters of a container ID, or the whole
/// ID if it is shorter.
fn short_id(id: &str) -> &str {
    id.get(..SHORT_ID_LEN).unwrap_or(id)
}

/// Resolve display metadata consistently for list and inspect responses.
fn display_metadata(
    docker_name: &str,
    labels: Option<&HashMap<String, String>>,
) -> (String, Option<String>) {
    let first_label = |keys: &[&str]| {
        keys.iter().find_map(|key| {
            labels
                .and_then(|labels| labels.get(*key))
                .filter(|value| !value.trim().is_empty())
                .cloned()
        })
    };
    let name = first_label(&["dev.dozzle.name", "coolify.serviceName"])
        .unwrap_or_else(|| docker_name.trim_start_matches('/').to_string());
    let project = first_label(&[
        "dev.dozzle.group",
        "coolify.projectName",
        "com.docker.compose.project",
    ]);
    (name, project)
}

/// Formats published ports for the Ports column, e.g. `8080→80, 53→53/udp`.
///
/// Takes `(host port, container port, protocol)` triples, from either the list
/// or the inspect response. Docker reports a port published on both IPv4 and
/// IPv6 once per address, so duplicates are dropped. TCP, the common case, gets
/// no suffix. `None` when nothing is published.
fn format_ports(ports: impl IntoIterator<Item = (u16, u16, String)>) -> Option<String> {
    let mut ports: Vec<_> = ports.into_iter().collect();
    ports.sort_unstable();
    ports.dedup();
    let mut formatted = String::new();
    for (public, private, protocol) in ports {
        if !formatted.is_empty() {
            formatted.push_str(", ");
        }
        let _ = write!(formatted, "{public}→{private}");
        if !protocol.is_empty() && protocol != "tcp" {
            let _ = write!(formatted, "/{protocol}");
        }
    }
    (!formatted.is_empty()).then_some(formatted)
}

/// How many restart-count inspects may be in flight at once while backfilling.
/// Kept well under the SSH pool's 8 channels per control master so a large
/// container list does not force extra SSH connections.
const RESTART_BACKFILL_CONCURRENCY: usize = 4;

/// Delay before the first reconnect attempt after losing a host.
const INITIAL_RECONNECT_DELAY: Duration = Duration::from_secs(1);
/// Upper bound on the reconnect backoff, so a long outage still gets retried
/// often enough to feel responsive when the daemon returns.
const MAX_RECONNECT_DELAY: Duration = Duration::from_secs(5);

/// Doubles the reconnect delay, saturating at [`MAX_RECONNECT_DELAY`].
fn next_reconnect_delay(current: Duration) -> Duration {
    (current * 2).min(MAX_RECONNECT_DELAY)
}

/// Returns true for host specs that point at a daemon on this machine.
///
/// Only `local` qualifies, and only while it resolves to the default socket or a
/// `unix://` one: `DOCKER_HOST` or a context can point it at a remote daemon. An
/// explicit `unix://` host may be a socket forwarded from another machine, so it
/// doesn't count (the same rule `main.rs` uses for the local system stats).
pub fn is_local_spec(host_spec: &str) -> bool {
    host_spec == "local"
        && is_local_endpoint(crate::docker::context::resolve_local_endpoint().as_deref())
}

/// Whether the endpoint `local` resolved to (`None` for the default socket) is on this machine.
fn is_local_endpoint(endpoint: Option<&str>) -> bool {
    endpoint.is_none_or(|e| e == "local" || e.starts_with("unix://"))
}

/// Represents a Docker host connection with its identifier
#[derive(Clone, Debug)]
pub struct DockerHost {
    pub host_id: HostId,
    pub docker: Docker,
    pub dozzle_url: Option<String>,
    pub filters: HashMap<String, Vec<String>>,
    /// Set for `ssh://` hosts; used to sample the remote machine's own stats
    pub ssh: Option<SshRunner>,
    /// Whether the daemon runs on this machine, which permits local cgroup fallbacks
    /// and puts its Docker line under the local System line. Comes from the host spec
    /// (see [`is_local_spec`]), never from `host_id`, which may be a custom name.
    pub is_local: bool,
    /// The `--host` spec this host was connected with (e.g. `ssh://me@nas`),
    /// so a `--panes` pane can run dtop against the same host. Empty when
    /// unknown, which turns panes off for this host.
    pub spec: String,
}

impl DockerHost {
    pub fn new(
        host_id: HostId,
        docker: Docker,
        dozzle_url: Option<String>,
        filters: HashMap<String, Vec<String>>,
        is_local: bool,
    ) -> Self {
        Self {
            host_id,
            docker,
            dozzle_url,
            filters,
            ssh: None,
            is_local,
            spec: String::new(),
        }
    }

    pub fn with_spec(mut self, spec: &str) -> Self {
        self.spec = spec.to_string();
        self
    }

    pub fn with_ssh(mut self, ssh: Option<SshRunner>) -> Self {
        self.ssh = ssh;
        self
    }

    /// Lists this host's containers (its filters applied, stopped ones
    /// included), each paired with its full ID.
    ///
    /// Start times and restart counts are left empty: the list API carries
    /// neither, so they need an inspect per container.
    pub async fn list_containers(
        &self,
    ) -> Result<Vec<(String, Container)>, bollard::errors::Error> {
        let mut list_options = ListContainersOptions {
            all: true, // Fetch all containers (including stopped ones)
            ..Default::default()
        };

        // Apply filters from DockerHost
        if !self.filters.is_empty() {
            list_options.filters = Some(self.filters.clone());
        }

        let container_list = self.docker.list_containers(Some(list_options)).await?;

        let mut containers = Vec::with_capacity(container_list.len());
        for container in container_list {
            let full_id = container.id.clone().unwrap_or_default();
            if full_id.is_empty() {
                tracing::warn!("Skipping container with empty ID");
                continue;
            }
            let truncated_id = short_id(&full_id).to_string();
            let docker_name = container
                .names
                .as_ref()
                .and_then(|names| names.first().map(String::as_str))
                .unwrap_or_default();
            let (name, compose_project) = display_metadata(docker_name, container.labels.as_ref());
            let ports = format_ports(container.ports.iter().flatten().filter_map(|port| {
                Some((
                    port.public_port?,
                    port.private_port,
                    port.typ.map(|typ| typ.to_string()).unwrap_or_default(),
                ))
            }));
            let state = container
                .state
                .as_ref()
                .and_then(|s| format!("{s:?}").parse().ok())
                .unwrap_or(ContainerState::Unknown);

            // Parse created timestamp from Unix timestamp
            let created = container
                .created
                .and_then(|timestamp| DateTime::from_timestamp(timestamp, 0));

            // Try to parse health status from Status field
            let health = container
                .status
                .as_ref()
                .and_then(|status| status.parse().ok());

            containers.push((
                full_id,
                Container {
                    id: truncated_id,
                    name,
                    state,
                    health,
                    created,
                    // The list API carries neither; see the inspect backfill
                    started: None,
                    stats: ContainerStats::default(),
                    host_id: self.host_id.clone(),
                    dozzle_url: self.dozzle_url.clone(),
                    restart_count: None,
                    compose_project,
                    image: container.image.clone(),
                    ports,
                },
            ));
        }
        Ok(containers)
    }

    /// Fetches the current list of containers and starts monitoring them.
    ///
    /// Also used to re-synchronize after the daemon comes back, so the emitted
    /// [`AppEvent::InitialContainerList`] is the authoritative list for this host.
    ///
    /// Returns the error when the daemon could not be queried.
    async fn fetch_initial_containers(
        &self,
        tx: &EventSender,
        active_containers: &mut HashMap<String, tokio::task::JoinHandle<()>>,
        restart_backfill: &mut Option<tokio::task::JoinHandle<()>>,
    ) -> Result<(), bollard::errors::Error> {
        let listed = match self.list_containers().await {
            Ok(list) => list,
            Err(e) => {
                tracing::warn!(
                    "Failed to list containers for host '{}': {}",
                    self.host_id,
                    e
                );
                return Err(e);
            }
        };

        let mut initial_containers = Vec::with_capacity(listed.len());
        let mut pending_restart_counts = Vec::with_capacity(listed.len());

        for (full_id, container) in listed {
            // Monitor running and paused containers: the stats stream works
            // across a pause, and there is no event to re-arm it on unpause
            if matches!(
                container.state,
                ContainerState::Running | ContainerState::Paused
            ) {
                self.start_container_monitoring(&container.id, tx, active_containers);
            }
            pending_restart_counts.push((full_id, container.id.clone()));
            initial_containers.push(container);
        }

        // Send the full list in one event. An empty list is still sent so a
        // re-synchronization after a reconnect clears out stale containers.
        let _ = tx
            .send(AppEvent::InitialContainerList(
                self.host_id.clone(),
                initial_containers,
            ))
            .await;

        // Replacing a backfill that is somehow still running would leak its task,
        // so stop the old one rather than dropping the handle.
        if let Some(previous) =
            restart_backfill.replace(self.spawn_restart_count_backfill(pending_restart_counts, tx))
        {
            previous.abort();
        }

        Ok(())
    }

    /// Fetches restart counts and start times in the background and streams
    /// them to the UI.
    ///
    /// The list API reports neither, so each container needs an inspect call. Doing that before sending the container list made first
    /// paint cost `container_count * round_trip` — seconds on a remote host with
    /// a large `docker ps -a`. The rows render without it instead, and the counts
    /// fill in as they arrive.
    ///
    /// The concurrency is deliberately small: over SSH every in-flight request
    /// takes a channel from the shared control masters, and an unbounded fan-out
    /// would spawn the connections the pool exists to avoid.
    fn spawn_restart_count_backfill(
        &self,
        containers: Vec<(String, String)>,
        tx: &EventSender,
    ) -> tokio::task::JoinHandle<()> {
        let host = self.clone();
        let tx = tx.clone();

        tokio::spawn(async move {
            futures_util::stream::iter(containers)
                .for_each_concurrent(RESTART_BACKFILL_CONCURRENCY, |(full_id, truncated_id)| {
                    let host = &host;
                    let tx = &tx;
                    async move {
                        let Ok(inspect) = host
                            .docker
                            .inspect_container(&full_id, None::<InspectContainerOptions>)
                            .await
                        else {
                            return;
                        };
                        let started = started_at(&inspect);
                        let key = ContainerKey::new(host.host_id.clone(), truncated_id);
                        let _ = tx
                            .send(AppEvent::ContainerInspected(
                                key,
                                inspect.restart_count,
                                started,
                            ))
                            .await;
                    }
                })
                .await;
        })
    }

    /// Whether a container that just started belongs in this host's list.
    ///
    /// `status`, `health` and `exited` are left out: they describe a moment,
    /// and only pick what the list starts with.
    async fn matches_filters(&self, container_id: &str) -> bool {
        let mut filters = self.filters.clone();
        filters.retain(|key, _| !matches!(key.as_str(), "status" | "health" | "exited"));
        if filters.is_empty() {
            return true;
        }
        let options = ListContainersOptions {
            all: true,
            filters: Some(filters),
            ..Default::default()
        };
        match self.docker.list_containers(Some(options)).await {
            Ok(list) => list.iter().any(|c| c.id.as_deref() == Some(container_id)),
            Err(e) => {
                tracing::warn!(
                    "Failed to check started container {container_id} on host '{}': {e}",
                    self.host_id
                );
                // A listed container would otherwise stay shown as stopped
                true
            }
        }
    }

    /// Monitors Docker events for container start/stop/die events
    async fn monitor_docker_events(
        &self,
        tx: &EventSender,
        active_containers: &mut HashMap<String, tokio::task::JoinHandle<()>>,
        since: i64,
    ) {
        // Start with base filters (type and event are always needed)
        let mut filters = HashMap::new();
        filters.insert("type".to_string(), vec!["container".to_string()]);
        filters.insert(
            "event".to_string(),
            vec![
                "start".to_string(),
                "die".to_string(),
                "stop".to_string(),
                "destroy".to_string(),
                "health_status".to_string(),
                "pause".to_string(),
                "unpause".to_string(),
            ],
        );

        // The one user filter both APIs match the same way. The rest are checked
        // when a container starts, see `matches_filters`
        if let Some(labels) = self.filters.get("label") {
            filters.insert("label".to_string(), labels.clone());
        }

        let events_options = EventsOptions {
            since: Some(since.to_string()),
            filters: Some(filters),
            ..Default::default()
        };

        let mut events_stream = self.docker.events(Some(events_options));

        while let Some(event_result) = events_stream.next().await {
            match event_result {
                Ok(event) => {
                    if let Some(actor) = event.actor {
                        let container_id = actor.id.clone().unwrap_or_default();
                        if container_id.is_empty() {
                            continue;
                        }
                        let action = event.action.unwrap_or_default();

                        match action.as_str() {
                            "start" if self.matches_filters(&container_id).await => {
                                self.handle_container_start(&container_id, tx, active_containers)
                                    .await;
                            }
                            "die" | "stop" => {
                                self.handle_container_stop(&container_id, tx, active_containers)
                                    .await;
                            }
                            "destroy" => {
                                self.handle_container_destroy(&container_id, tx, active_containers)
                                    .await;
                            }
                            // The stats stream keeps running through a pause, so
                            // only the displayed state needs to change
                            "pause" | "unpause" => {
                                // Only a running container can be paused, so
                                // unpausing always returns it to running
                                let state = if action == "pause" {
                                    ContainerState::Paused
                                } else {
                                    ContainerState::Running
                                };
                                let key = ContainerKey::new(
                                    self.host_id.clone(),
                                    short_id(&container_id).to_string(),
                                );
                                let _ = tx.send(AppEvent::ContainerStateChanged(key, state)).await;
                            }
                            a if a.starts_with("health_status") => {
                                self.handle_health_status_change(&container_id, a, &actor, tx)
                                    .await;
                            }
                            _ => {}
                        }
                    }
                }
                Err(e) => {
                    // The stream is finished, whatever the error was: it is a
                    // `FramedRead`, which routes both decode and transport errors
                    // through `has_errored` and then returns `None` on the next
                    // poll (tokio-rs/tokio#3976). Reading on would just see the
                    // end of the stream, so hand back to the caller to reconnect
                    // and re-synchronize — events can be missed while
                    // re-subscribing, which a re-list repairs.
                    tracing::warn!(
                        "Docker event stream error for host '{}': {}",
                        self.host_id,
                        e
                    );
                    return;
                }
            }
        }
    }

    /// Blocks until the daemon answers a ping again, retrying with a capped backoff.
    ///
    /// Always sleeps before the first attempt so a daemon that drops the event
    /// stream repeatedly cannot spin the reconnect loop.
    async fn wait_until_reachable(&self) {
        const PING_TIMEOUT: Duration = Duration::from_secs(10);

        let mut delay = INITIAL_RECONNECT_DELAY;

        loop {
            tokio::time::sleep(delay).await;

            if let Ok(Ok(_)) = tokio::time::timeout(PING_TIMEOUT, self.docker.ping()).await {
                return;
            }

            delay = next_reconnect_delay(delay);
        }
    }

    /// Fetches the host's CPU count and total memory for the system stats header.
    ///
    /// Best-effort: on failure the host just has no header line, which is not
    /// worth surfacing as a connection error.
    async fn send_host_info(&self, tx: &EventSender) {
        match self.docker.info().await {
            Ok(info) => {
                let host_info = HostInfo {
                    cpus: info.ncpu.unwrap_or(0).max(0) as u32,
                    memory_total_bytes: info.mem_total.unwrap_or(0).max(0) as u64,
                };
                let _ = tx
                    .send(AppEvent::HostInfo(self.host_id.clone(), host_info))
                    .await;
            }
            Err(e) => tracing::warn!("Failed to fetch info for host '{}': {e}", self.host_id),
        }
    }

    /// Starts monitoring a container by spawning a stats stream task
    fn start_container_monitoring(
        &self,
        truncated_id: &str,
        tx: &EventSender,
        active_containers: &mut HashMap<String, tokio::task::JoinHandle<()>>,
    ) {
        let tx_clone = tx.clone();
        let host_clone = self.clone();
        let truncated_id_clone = truncated_id.to_string();

        let handle = tokio::spawn(async move {
            stream_container_stats(host_clone, truncated_id_clone, tx_clone).await;
        });

        // Replacing an entry without aborting it would leave the old task
        // streaming stats for the same container forever, with no handle left to
        // stop it. Re-listing after a reconnect goes through here for every
        // running container, so this is not a rare path.
        if let Some(previous) = active_containers.insert(truncated_id.to_string(), handle) {
            previous.abort();
        }
    }

    /// Whether a stats task for this container is still alive.
    ///
    /// A finished task leaves its handle behind — the map is only pruned by
    /// stop/die/destroy events — so `contains_key` alone would report a container
    /// as monitored long after its stats stream gave up, and nothing would ever
    /// re-arm it.
    fn is_monitored(
        truncated_id: &str,
        active_containers: &HashMap<String, tokio::task::JoinHandle<()>>,
    ) -> bool {
        active_containers
            .get(truncated_id)
            .is_some_and(|handle| !handle.is_finished())
    }

    /// Handles a container start event
    async fn handle_container_start(
        &self,
        container_id: &str,
        tx: &EventSender,
        active_containers: &mut HashMap<String, tokio::task::JoinHandle<()>>,
    ) {
        let truncated_id = short_id(container_id).to_string();
        let key = ContainerKey::new(self.host_id.clone(), truncated_id.clone());

        // Get container details
        let inspect = self
            .docker
            .inspect_container(container_id, None::<InspectContainerOptions>)
            .await
            .inspect_err(|e| {
                tracing::warn!(
                    "Failed to inspect started container {truncated_id} on host '{}': {e}",
                    self.host_id
                )
            });
        if let Ok(inspect) = inspect {
            let labels = inspect
                .config
                .as_ref()
                .and_then(|config| config.labels.as_ref());
            let (name, compose_project) =
                display_metadata(inspect.name.as_deref().unwrap_or_default(), labels);

            // We received a "start" event, so the container is running.
            // Don't trust inspect state here — there's a race where inspect
            // can still report "restarting" right after the start event fires.
            let state = ContainerState::Running;

            // Parse health status from state (None if no health check configured)
            let health = inspect
                .state
                .as_ref()
                .and_then(|s| s.health.as_ref())
                .and_then(|h| h.status.as_ref())
                .and_then(|status| format!("{status:?}").parse().ok());

            // Parse created timestamp from RFC3339 string
            let created = inspect.created.as_ref().and_then(|created_str| {
                DateTime::parse_from_rfc3339(created_str)
                    .ok()
                    .map(|dt| dt.with_timezone(&Utc))
            });

            let started = started_at(&inspect);
            let restart_count = inspect.restart_count;

            let image = inspect
                .config
                .as_ref()
                .and_then(|config| config.image.clone());

            // Keys are "<container port>/<protocol>"; an unpublished port has
            // no bindings, and a binding without a host port is skipped.
            let ports = format_ports(
                inspect
                    .network_settings
                    .as_ref()
                    .and_then(|settings| settings.ports.as_ref())
                    .into_iter()
                    .flatten()
                    .flat_map(|(spec, bindings)| {
                        let (private, protocol) = spec.split_once('/').unwrap_or((spec, "tcp"));
                        let private = private.parse::<u16>().ok();
                        bindings.iter().flatten().filter_map(move |binding| {
                            let public = binding.host_port.as_deref()?.parse().ok()?;
                            Some((public, private?, protocol.to_string()))
                        })
                    }),
            );

            if !Self::is_monitored(&truncated_id, active_containers) {
                // New container or restarted container — create/update and start monitoring
                let container = Container {
                    id: truncated_id.clone(),
                    name: name.clone(),
                    state,
                    health,
                    created,
                    started,
                    stats: ContainerStats::default(),
                    host_id: self.host_id.clone(),
                    dozzle_url: self.dozzle_url.clone(),
                    restart_count,
                    compose_project,
                    image,
                    ports,
                };

                let _ = tx.send(AppEvent::ContainerCreated(container)).await;

                self.start_container_monitoring(&truncated_id, tx, active_containers);
            } else {
                // Container already monitored (e.g., "start" event without preceding "die")
                // — just update the state to Running, and the start time
                let _ = tx
                    .send(AppEvent::ContainerStateChanged(key.clone(), state))
                    .await;
                let _ = tx
                    .send(AppEvent::ContainerInspected(key, restart_count, started))
                    .await;
            }
        }
    }

    /// Handles a container stop/die event
    async fn handle_container_stop(
        &self,
        container_id: &str,
        tx: &EventSender,
        active_containers: &mut HashMap<String, tokio::task::JoinHandle<()>>,
    ) {
        let truncated_id = short_id(container_id).to_string();

        // Stop stats monitoring but keep the container in the list
        if let Some(handle) = active_containers.remove(&truncated_id) {
            handle.abort();
        }

        // Also for unmonitored ones, e.g. a container listed as restarting
        // that gives up: it would otherwise show "restarting" forever
        let key = ContainerKey::new(self.host_id.clone(), truncated_id);
        let _ = tx
            .send(AppEvent::ContainerStateChanged(key, ContainerState::Exited))
            .await;
    }

    /// Handles a container destroy event (when container is actually removed)
    async fn handle_container_destroy(
        &self,
        container_id: &str,
        tx: &EventSender,
        active_containers: &mut HashMap<String, tokio::task::JoinHandle<()>>,
    ) {
        let truncated_id = short_id(container_id).to_string();

        // Stop monitoring if still active and remove from UI
        if let Some(handle) = active_containers.remove(&truncated_id) {
            handle.abort();
        }

        let key = ContainerKey::new(self.host_id.clone(), truncated_id);
        let _ = tx.send(AppEvent::ContainerDestroyed(key)).await;
    }

    /// Handles a health_status event
    async fn handle_health_status_change(
        &self,
        container_id: &str,
        action: &str,
        actor: &bollard::models::EventActor,
        tx: &EventSender,
    ) {
        let truncated_id = short_id(container_id).to_string();

        // Docker emits actions like "health_status: healthy" — parse from the action first.
        let health = action.parse().ok().or_else(|| {
            actor
                .attributes
                .as_ref()
                .and_then(|attrs| {
                    attrs
                        .get("health_status")
                        .or_else(|| attrs.get("HealthStatus"))
                })
                .and_then(|status| status.parse().ok())
        });

        // Fallback: inspect the container if we couldn't parse the status from the event.
        let health = match health {
            Some(h) => Some(h),
            None => {
                if let Ok(inspect) = self
                    .docker
                    .inspect_container(container_id, None::<InspectContainerOptions>)
                    .await
                {
                    inspect
                        .state
                        .as_ref()
                        .and_then(|s| s.health.as_ref())
                        .and_then(|h| h.status.as_ref())
                        .and_then(|status| format!("{status:?}").parse().ok())
                } else {
                    None
                }
            }
        };

        // Only send event if we have a valid health status
        if let Some(health_status) = health {
            let key = ContainerKey::new(self.host_id.clone(), truncated_id);
            let _ = tx
                .send(AppEvent::ContainerHealthChanged(key, health_status))
                .await;
        }
    }

    /// Starts a container
    pub async fn start_container(&self, container_id: &str) -> Result<(), String> {
        use bollard::query_parameters::StartContainerOptions;

        let options = StartContainerOptions { detach_keys: None };

        self.docker
            .start_container(container_id, Some(options))
            .await
            .map(|_| ())
            .map_err(|e| format!("Failed to start container: {e}"))
    }

    /// Stops a container with a 10-second timeout
    pub async fn stop_container(&self, container_id: &str) -> Result<(), String> {
        use bollard::query_parameters::StopContainerOptions;

        let options = StopContainerOptions {
            signal: None,
            t: Some(10), // 10 second timeout before force kill
        };

        self.docker
            .stop_container(container_id, Some(options))
            .await
            .map(|_| ())
            .map_err(|e| format!("Failed to stop container: {e}"))
    }

    /// Restarts a container with a 10-second timeout
    pub async fn restart_container(&self, container_id: &str) -> Result<(), String> {
        use bollard::query_parameters::RestartContainerOptions;

        let options = RestartContainerOptions {
            signal: None,
            t: Some(10), // 10 second timeout before force kill
        };

        self.docker
            .restart_container(container_id, Some(options))
            .await
            .map_err(|e| format!("Failed to restart container: {e}"))
    }

    /// Pauses a container (freezes its processes)
    pub async fn pause_container(&self, container_id: &str) -> Result<(), String> {
        self.docker
            .pause_container(container_id)
            .await
            .map_err(|e| format!("Failed to pause container: {e}"))
    }

    /// Unpauses a paused container
    pub async fn unpause_container(&self, container_id: &str) -> Result<(), String> {
        self.docker
            .unpause_container(container_id)
            .await
            .map_err(|e| format!("Failed to unpause container: {e}"))
    }

    /// Removes a container (with force option if needed)
    pub async fn remove_container(&self, container_id: &str) -> Result<(), String> {
        use bollard::query_parameters::RemoveContainerOptions;

        let options = RemoveContainerOptions {
            force: true, // Force removal even if running
            v: false,    // Don't remove volumes
            link: false,
        };

        self.docker
            .remove_container(container_id, Some(options))
            .await
            .map_err(|e| format!("Failed to remove container: {e}"))
    }

    /// Runs an interactive shell session inside a container
    /// This function takes over the terminal completely until the shell exits
    pub async fn run_shell_session(
        &self,
        container_id: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        crate::docker::shell::run_shell_session(self, container_id).await
    }
}

/// Manages container monitoring for a specific Docker host: fetches the container
/// list, listens for Docker events, and reconnects when the daemon goes away.
///
/// The daemon restarting (e.g. during a `docker` package upgrade) drops the socket
/// and ends the event stream. Rather than exiting — which left the UI frozen on a
/// stale, usually empty list — this keeps pinging the host and re-synchronizes the
/// container list once it answers again.
pub async fn container_manager(host: DockerHost, tx: EventSender) {
    let mut active_containers: HashMap<String, tokio::task::JoinHandle<()>> = HashMap::new();
    let mut restart_backfill: Option<tokio::task::JoinHandle<()>> = None;

    loop {
        // Refreshed on every (re)connect, since a daemon restart may come with a
        // resized VM. Spawned so it doesn't hold up the container list.
        tokio::spawn({
            let host = host.clone();
            let tx = tx.clone();
            async move { host.send_host_info(&tx).await }
        });

        // Fetch the container list and start monitoring; then follow the event
        // stream until the connection to the daemon breaks. Events are read
        // from before the list, so changes made while it loads aren't lost.
        // Replaying a few is harmless: they apply in order and converge.
        // shortcut: the margin absorbs up to 30s of clock skew with the daemon;
        // use the daemon's clock (`SystemTime` from info) if that proves short.
        let events_since = Utc::now().timestamp() - 30;
        match host
            .fetch_initial_containers(&tx, &mut active_containers, &mut restart_backfill)
            .await
        {
            Ok(()) => {
                host.monitor_docker_events(&tx, &mut active_containers, events_since)
                    .await;
            }
            // The daemon rejected the request (e.g. a misspelled filter):
            // retrying can't fix it, so report it instead of flapping
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 400..=499,
                message,
            }) => {
                let _ = tx
                    .send(AppEvent::ConnectionError(host.host_id.clone(), message))
                    .await;
                for (_, handle) in active_containers.drain() {
                    handle.abort();
                }
                if let Some(handle) = restart_backfill.take() {
                    handle.abort();
                }
                return;
            }
            Err(_) => {}
        }

        // The per-container stats streams die with the connection; drop them so
        // the reconnect starts from a clean slate.
        for (_, handle) in active_containers.drain() {
            handle.abort();
        }
        // Likewise the restart-count backfill: its results describe the container
        // list from before the outage.
        if let Some(handle) = restart_backfill.take() {
            handle.abort();
        }

        // The UI is gone (app quitting) — nothing left to monitor.
        if tx.is_closed() {
            return;
        }

        tracing::warn!(
            "Lost connection to Docker host '{}', attempting to reconnect",
            host.host_id
        );
        let _ = tx
            .send(AppEvent::HostDisconnected(host.host_id.clone()))
            .await;

        host.wait_until_reachable().await;

        if tx.is_closed() {
            return;
        }

        tracing::info!("Reconnected to Docker host '{}'", host.host_id);
        let _ = tx
            .send(AppEvent::HostReconnected(host.host_id.clone()))
            .await;
    }
}

/// Like [`connect_docker`], but for `ssh://` hosts also returns an [`SshRunner`]
/// for running commands on that host over the same SSH connections.
pub fn connect_docker_with_runner(
    host: &str,
) -> Result<(Docker, Option<SshRunner>), Box<dyn std::error::Error>> {
    if host.starts_with("ssh://") {
        connect_ssh(host).map(|(docker, runner)| (docker, Some(runner)))
    } else {
        Ok((connect_docker(host)?, None))
    }
}

fn connect_ssh(host: &str) -> Result<(Docker, SshRunner), Box<dyn std::error::Error>> {
    use tracing::{debug, error};

    debug!("Connecting to Docker via SSH: {}", host);
    debug!(
        "SSH timeout: 120 seconds, API version: {}",
        API_DEFAULT_VERSION
    );

    // Connect via SSH with 120 second timeout. Uses our own connector instead
    // of `Docker::connect_with_ssh` because bollard drops the `ssh://` scheme
    // before resolving the destination, which breaks custom ports (#335).
    crate::docker::ssh::connect_with_ssh(
        host,
        120, // timeout in seconds
        API_DEFAULT_VERSION,
    )
    .map_err(|e| {
        error!("SSH Docker connection failed for '{}': {:?}", host, e);
        debug!("Bollard SSH error type: {}", std::any::type_name_of_val(&e));
        e.into()
    })
}

/// Connects to Docker based on the host string
///
/// # Arguments
/// * `host` - Host specification string (e.g., "local", "unix:///path/to/docker.sock", "ssh://user@host", "tcp://host:port", "tls://host:port")
///
/// The `"local"` host follows the Docker CLI's endpoint resolution: it honors the
/// `DOCKER_HOST` and `DOCKER_CONTEXT` environment variables and the active context
/// from `~/.docker/config.json`, so it works with colima, Rancher Desktop, etc.
///
/// # Returns
/// * `Ok(Docker)` - Successfully connected Docker instance
/// * `Err` - Connection error with details
///
/// # Examples
/// ```ignore
/// let docker = connect_docker("local")?;
/// let docker = connect_docker("ssh://user@host")?;
/// let docker = connect_docker("tcp://host:2375")?;
/// let docker = connect_docker("tls://host:2376")?;
/// ```
pub fn connect_docker(host: &str) -> Result<Docker, Box<dyn std::error::Error>> {
    use tracing::{debug, error};

    if host == "local" {
        // Follow the Docker CLI's endpoint resolution (DOCKER_HOST, DOCKER_CONTEXT,
        // config.json currentContext) so dtop works with colima, Rancher Desktop, etc.
        // Guard against a resolved endpoint of "local" (e.g. DOCKER_HOST=local) to
        // avoid infinite recursion back into this branch.
        if let Some(endpoint) = crate::docker::context::resolve_local_endpoint()
            && endpoint != "local"
        {
            debug!("Resolved local Docker endpoint to: {}", endpoint);
            return connect_docker(&endpoint);
        }

        debug!("Connecting to local Docker daemon using default socket");
        Docker::connect_with_local_defaults().map_err(|e| {
            error!("Local Docker connection failed: {:?}", e);
            e.into()
        })
    } else if host.starts_with("unix://") {
        debug!("Connecting to Docker via Unix socket: {}", host);
        Docker::connect_with_unix(host, 120, API_DEFAULT_VERSION).map_err(|e| {
            error!(
                "Unix socket Docker connection failed for '{}': {:?}",
                host, e
            );
            e.into()
        })
    } else if host.starts_with("ssh://") {
        connect_ssh(host).map(|(docker, _)| docker)
    } else if host.starts_with("tls://") {
        // Connect via TLS using environment variables for certificates
        // Expects DOCKER_CERT_PATH to be set with key.pem, cert.pem, and ca.pem files
        let cert_path = std::env::var("DOCKER_CERT_PATH")
            .unwrap_or_else(|_| format!("{}/.docker", std::env::var("HOME").unwrap_or_default()));

        let cert_dir = std::path::Path::new(&cert_path);
        let key_path = cert_dir.join("key.pem");
        let cert_path = cert_dir.join("cert.pem");
        let ca_path = cert_dir.join("ca.pem");

        // Convert tls:// to tcp:// for Bollard
        let tcp_host = host.replace("tls://", "tcp://");

        Ok(Docker::connect_with_ssl(
            &tcp_host,
            &key_path,
            &cert_path,
            &ca_path,
            120, // timeout in seconds
            API_DEFAULT_VERSION,
        )?)
    } else if host.starts_with("tcp://") {
        // Connect via TCP (remote Docker daemon)
        Ok(Docker::connect_with_http(
            host,
            120, // timeout in seconds
            API_DEFAULT_VERSION,
        )?)
    } else {
        Err(format!(
            "Invalid host format: '{host}'. Use 'local', 'unix:///path/to/docker.sock', 'ssh://user@host[:port]', 'tcp://host:port', or 'tls://host:port'"
        )
        .into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_endpoints_on_this_machine_are_local() {
        assert!(is_local_endpoint(None));
        assert!(is_local_endpoint(Some("unix:///var/run/docker.sock")));
        assert!(!is_local_endpoint(Some("tcp://10.0.0.5:2375")));
        assert!(!is_local_endpoint(Some("ssh://user@remote")));
        assert!(!is_local_spec("unix:///tmp/forwarded.sock"));
        assert!(!is_local_spec("ssh://user@server1"));
    }

    #[test]
    fn format_ports_dedups_sorts_and_suffixes_non_tcp() {
        let tcp = |public, private| (public, private, "tcp".to_string());
        assert_eq!(
            format_ports([
                tcp(8080, 80),
                (53, 53, "udp".to_string()),
                tcp(8080, 80), // same port on IPv6
                (443, 443, String::new()),
            ]),
            Some("53→53/udp, 443→443, 8080→80".to_string())
        );
        assert_eq!(format_ports([]), None);
    }

    #[test]
    fn display_metadata_resolves_label_precedence_and_empty_fallbacks() {
        let mut labels = HashMap::from([
            ("dev.dozzle.name".into(), "Custom name".into()),
            ("coolify.serviceName".into(), "Coolify service".into()),
            ("dev.dozzle.group".into(), "Custom group".into()),
            ("coolify.projectName".into(), "Coolify project".into()),
            (
                "com.docker.compose.project".into(),
                "compose-project".into(),
            ),
        ]);
        assert_eq!(
            display_metadata("/docker-name", Some(&labels)),
            ("Custom name".into(), Some("Custom group".into()))
        );

        labels.remove("dev.dozzle.name");
        labels.insert("dev.dozzle.group".into(), "  ".into());
        assert_eq!(
            display_metadata("/docker-name", Some(&labels)),
            ("Coolify service".into(), Some("Coolify project".into()))
        );

        labels.insert("coolify.serviceName".into(), "".into());
        labels.remove("coolify.projectName");
        assert_eq!(
            display_metadata("/docker-name", Some(&labels)),
            ("docker-name".into(), Some("compose-project".into()))
        );
        assert_eq!(
            display_metadata("/docker-name", None),
            ("docker-name".into(), None)
        );
        assert_eq!(
            display_metadata("", Some(&HashMap::new())),
            (String::new(), None)
        );
    }

    #[test]
    fn short_id_truncates_to_docker_short_form() {
        assert_eq!(short_id("0123456789abcdef0123"), "0123456789ab");
        assert_eq!(short_id("short"), "short");
    }

    #[test]
    fn reconnect_delay_backs_off_and_caps() {
        let mut delay = INITIAL_RECONNECT_DELAY;
        assert_eq!(delay, Duration::from_secs(1));

        delay = next_reconnect_delay(delay);
        assert_eq!(delay, Duration::from_secs(2));

        delay = next_reconnect_delay(delay);
        assert_eq!(delay, Duration::from_secs(4));

        // Caps rather than growing without bound, so a long outage is still
        // noticed promptly once the daemon returns.
        delay = next_reconnect_delay(delay);
        assert_eq!(delay, MAX_RECONNECT_DELAY);

        delay = next_reconnect_delay(delay);
        assert_eq!(delay, MAX_RECONNECT_DELAY);
    }

    /// A stats task that ended on its own leaves its handle in the map — only
    /// stop/die/destroy events prune it — so "is this container monitored?" has
    /// to ask whether the task is still alive. Answering from `contains_key`
    /// alone left a container whose stats stream had given up stuck at zero,
    /// with even a restart unable to re-arm it.
    #[tokio::test]
    async fn is_monitored_reports_a_finished_stats_task_as_not_monitored() {
        let mut active: HashMap<String, tokio::task::JoinHandle<()>> = HashMap::new();

        // A handle whose task has run to completion, as a stats stream that gave
        // up leaves behind.
        let finished = tokio::spawn(async {});
        while !finished.is_finished() {
            tokio::task::yield_now().await;
        }
        active.insert("dead".to_string(), finished);
        active.insert(
            "alive".to_string(),
            tokio::spawn(std::future::pending::<()>()),
        );

        assert!(DockerHost::is_monitored("alive", &active));
        assert!(!DockerHost::is_monitored("dead", &active));
        assert!(!DockerHost::is_monitored("unknown", &active));
    }
}
