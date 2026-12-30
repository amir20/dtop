//! End-to-end tests for the reconnect state machine in
//! [`crate::docker::connection::container_manager`].
//!
//! These drive a real Bollard client against a stand-in daemon on a unix socket,
//! so the daemon can be killed and restarted mid-test the way a `docker` package
//! upgrade does. Unix sockets only; the test CI runs on Linux.
#![cfg(unix)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};

use crate::core::types::{AppEvent, ContainerState, HostInfo};
use crate::docker::connection::{DockerHost, connect_docker, container_manager};

/// How long a test waits for an expected event before giving up. Generous
/// because the reconnect backoff sleeps a second between ping attempts.
const EVENT_TIMEOUT: Duration = Duration::from_secs(20);

/// A minimal stand-in for `dockerd`: it serves only the endpoints the container
/// manager touches and can be stopped and restarted on the same socket path.
struct FakeDocker {
    path: PathBuf,
    acceptor: Option<JoinHandle<()>>,
    containers_json: &'static str,
    /// Newline-delimited event JSON sent on each `/events` stream before it idles
    events: &'static str,
}

impl FakeDocker {
    /// Binds the socket and starts serving `containers_json` as the container list.
    fn start(path: &Path, containers_json: &'static str) -> Self {
        Self::start_with_events(path, containers_json, "")
    }

    /// Like [`FakeDocker::start`], also sending `events` on the event stream.
    fn start_with_events(path: &Path, containers_json: &'static str, events: &'static str) -> Self {
        let mut daemon = Self {
            path: path.to_path_buf(),
            acceptor: None,
            containers_json,
            events,
        };
        daemon.restart(containers_json);
        daemon
    }

    /// (Re)binds the socket, optionally serving a different container list — used
    /// to prove that a reconnect picks up changes made while the daemon was down.
    fn restart(&mut self, containers_json: &'static str) {
        self.stop();
        self.containers_json = containers_json;

        // A dropped UnixListener leaves its socket file behind, so clear it out
        // before rebinding at the same path.
        let _ = std::fs::remove_file(&self.path);
        let listener = UnixListener::bind(&self.path).expect("bind fake docker socket");
        let events = self.events;

        self.acceptor = Some(tokio::spawn(async move {
            // Connections live in a JoinSet owned by this task: aborting the task
            // drops the set, which aborts every connection and closes its socket —
            // exactly what a daemon going away looks like to a client.
            let mut connections = JoinSet::new();

            while let Ok((stream, _)) = listener.accept().await {
                connections.spawn(handle_connection(stream, containers_json, events));
            }
        }));
    }

    /// Kills the daemon: stops accepting and drops every open connection.
    fn stop(&mut self) {
        if let Some(acceptor) = self.acceptor.take() {
            acceptor.abort();
        }
    }
}

impl Drop for FakeDocker {
    fn drop(&mut self) {
        self.stop();
        let _ = std::fs::remove_file(&self.path);
    }
}

/// A container list the fake daemon answers with a 400, as for a bad filter.
const REJECTED_LIST: &str = "<rejected>";

/// Serves requests on one connection until the client goes away.
async fn handle_connection(
    mut stream: UnixStream,
    containers_json: &'static str,
    events: &'static str,
) {
    let mut buffer = Vec::new();

    loop {
        // Read up to the end of the request head. Bollard only sends bodyless GETs
        // to the endpoints we serve, so the head is the whole request.
        let head_end = loop {
            if let Some(index) = find_head_end(&buffer) {
                break index;
            }

            let mut chunk = [0u8; 1024];
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => return, // client closed
                Ok(n) => buffer.extend_from_slice(&chunk[..n]),
            }
        };

        let request = String::from_utf8_lossy(&buffer[..head_end]).to_string();
        buffer.drain(..head_end);

        let path = request
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .unwrap_or("")
            .to_string();

        if path.contains("/events") {
            // Headers only: the event stream stays open with no events until the
            // daemon is stopped, which is when the client sees the connection drop.
            let ok = stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n",
                )
                .await;
            if ok.is_err() {
                return;
            }
            if !events.is_empty() {
                let chunk = format!("{:x}\r\n{events}\r\n", events.len());
                if stream.write_all(chunk.as_bytes()).await.is_err() {
                    return;
                }
            }
            let _ = stream.flush().await;

            // Park forever; the task is aborted when the daemon stops.
            std::future::pending::<()>().await;
            return;
        }

        let body = if path.contains("/_ping") {
            "OK".to_string()
        } else if path.contains("/info") {
            r#"{"NCPU":4,"MemTotal":8589934592}"#.to_string()
        } else if path.contains("/containers/json") && containers_json == REJECTED_LIST {
            let body = r#"{"message":"invalid filter 'status=runing'"}"#;
            let response = format!(
                "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            if stream.write_all(response.as_bytes()).await.is_err() {
                return;
            }
            continue;
        } else if path.contains("/containers/json") {
            containers_json.to_string()
        } else if path.contains("/containers/") && path.ends_with("/json") {
            // Container inspect — only `RestartCount` and `StartedAt` are read
            // from it. Non-zero so a backfilled count is distinguishable from
            // the default.
            r#"{"RestartCount":3,"State":{"StartedAt":"2026-10-14T09:00:01Z"}}"#.to_string()
        } else {
            // Anything else (e.g. the stats stream) is not part of these tests.
            let _ = stream
                .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                .await;
            continue;
        };

        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );

        if stream.write_all(response.as_bytes()).await.is_err() {
            return;
        }
    }
}

/// Returns the index just past the blank line terminating an HTTP request head.
fn find_head_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
}

/// Waits for the first event matching `predicate`, failing the test on timeout.
async fn wait_for<T>(
    rx: &mut mpsc::Receiver<AppEvent>,
    what: &str,
    mut predicate: impl FnMut(&AppEvent) -> Option<T>,
) -> T {
    let deadline = tokio::time::Instant::now() + EVENT_TIMEOUT;

    loop {
        let event = tokio::time::timeout_at(deadline, rx.recv())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
            .unwrap_or_else(|| panic!("event channel closed while waiting for {what}"));

        if let Some(value) = predicate(&event) {
            return value;
        }
    }
}

/// Socket paths are scoped to the process: the module tree is compiled into more
/// than one test binary, and unix socket paths are global state.
fn socket_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("dtop-test-{}-{name}.sock", std::process::id()))
}

/// Leaves a socket file at `path` with nothing listening on it.
///
/// Bollard refuses to build a client for a socket that does not exist at all, so
/// "daemon is down" has to be modelled as a leftover socket file that refuses
/// connections — which is also what a stopped daemon leaves behind.
fn dead_socket(path: &Path) {
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path).expect("bind socket");
    drop(listener);
    assert!(path.exists(), "dropping the listener should leave the file");
}

fn docker_host(path: &Path) -> DockerHost {
    let docker = connect_docker(&format!("unix://{}", path.display())).expect("connect to socket");
    DockerHost::new("test".to_string(), docker, None, HashMap::new(), false)
}

/// The whole point of the fix: a daemon that goes away and comes back should
/// leave the container manager running, reporting the outage and re-syncing.
#[tokio::test]
async fn container_manager_reconnects_after_daemon_restart() {
    const BEFORE: &str =
        r#"[{"Id":"aaaaaaaaaaaa1111","Names":["/web"],"State":"exited","Created":1700000000}]"#;
    // The daemon comes back with a different set of containers, so a resync is
    // distinguishable from stale state left over from before the outage.
    const AFTER: &str =
        r#"[{"Id":"bbbbbbbbbbbb2222","Names":["/db"],"State":"exited","Created":1700000000}]"#;

    let path = socket_path("reconnect");
    let mut daemon = FakeDocker::start(&path, BEFORE);

    let (tx, mut rx) = mpsc::channel::<AppEvent>(100);
    let manager = tokio::spawn(container_manager(docker_host(&path), tx));

    let names = wait_for(&mut rx, "the initial container list", |event| match event {
        AppEvent::InitialContainerList(_, list) => {
            Some(list.iter().map(|c| c.name.clone()).collect::<Vec<_>>())
        }
        _ => None,
    })
    .await;
    assert_eq!(names, vec!["web"]);

    // The daemon goes away, as during a package upgrade.
    daemon.stop();

    wait_for(&mut rx, "HostDisconnected", |event| match event {
        AppEvent::HostDisconnected(host_id) => Some(host_id.clone()),
        _ => None,
    })
    .await;

    // ...and comes back with a different container set.
    daemon.restart(AFTER);

    wait_for(&mut rx, "HostReconnected", |event| match event {
        AppEvent::HostReconnected(host_id) => Some(host_id.clone()),
        _ => None,
    })
    .await;

    let names = wait_for(
        &mut rx,
        "the re-synced container list",
        |event| match event {
            AppEvent::InitialContainerList(_, list) => {
                Some(list.iter().map(|c| c.name.clone()).collect::<Vec<_>>())
            }
            _ => None,
        },
    )
    .await;
    assert_eq!(
        names,
        vec!["db"],
        "reconnect should re-sync from the daemon, not replay pre-outage state"
    );

    manager.abort();
}

/// `docker pause` stops a container's processes without stopping the
/// container, so it only shows up as a state change.
#[tokio::test]
async fn pause_and_unpause_events_change_the_displayed_state() {
    const CONTAINERS: &str =
        r#"[{"Id":"aaaaaaaaaaaa1111","Names":["/web"],"State":"exited","Created":1700000000}]"#;
    const EVENTS: &str = concat!(
        r#"{"Type":"container","Action":"pause","Actor":{"ID":"aaaaaaaaaaaa1111"}}"#,
        "\n",
        r#"{"Type":"container","Action":"unpause","Actor":{"ID":"aaaaaaaaaaaa1111"}}"#,
        "\n",
    );

    let path = socket_path("pause");
    let _daemon = FakeDocker::start_with_events(&path, CONTAINERS, EVENTS);
    let (tx, mut rx) = mpsc::channel::<AppEvent>(100);
    let manager = tokio::spawn(container_manager(docker_host(&path), tx));

    let state_change = |event: &AppEvent| match event {
        AppEvent::ContainerStateChanged(key, state) => {
            Some((key.container_id.clone(), state.clone()))
        }
        _ => None,
    };
    let paused = wait_for(&mut rx, "the pause", state_change).await;
    assert_eq!(paused, ("aaaaaaaaaaaa".to_string(), ContainerState::Paused));
    let unpaused = wait_for(&mut rx, "the unpause", state_change).await;
    assert_eq!(
        unpaused,
        ("aaaaaaaaaaaa".to_string(), ContainerState::Running)
    );

    manager.abort();
}

/// The system stats header needs each host's capacity, and a daemon restart may
/// come back on a resized VM, so `docker info` is fetched on every (re)connect.
#[tokio::test]
async fn host_info_is_sent_on_connect_and_reconnect() {
    let path = socket_path("host-info");
    let mut daemon = FakeDocker::start(&path, "[]");

    let (tx, mut rx) = mpsc::channel::<AppEvent>(100);
    let manager = tokio::spawn(container_manager(docker_host(&path), tx));

    let expected = HostInfo {
        cpus: 4,
        memory_total_bytes: 8 * 1024 * 1024 * 1024,
    };
    let host_info = |event: &AppEvent| match event {
        AppEvent::HostInfo(host_id, info) => Some((host_id.clone(), *info)),
        _ => None,
    };

    let first = wait_for(&mut rx, "HostInfo on connect", host_info).await;
    assert_eq!(first, ("test".to_string(), expected));

    daemon.stop();
    wait_for(&mut rx, "HostDisconnected", |event| match event {
        AppEvent::HostDisconnected(_) => Some(()),
        _ => None,
    })
    .await;
    daemon.restart("[]");

    let again = wait_for(&mut rx, "HostInfo on reconnect", host_info).await;
    assert_eq!(again, ("test".to_string(), expected));

    manager.abort();
}

/// Restart counts need an inspect per container, which the list API cannot
/// provide. Doing that before sending the list made first paint cost
/// `container_count * round_trip`, so the list now goes out first and the counts
/// are backfilled behind it.
#[tokio::test]
async fn restart_counts_are_backfilled_after_the_container_list() {
    const CONTAINERS: &str = r#"[
        {"Id":"aaaaaaaaaaaa1111","Names":["/web"],"State":"exited","Created":1700000000},
        {"Id":"bbbbbbbbbbbb2222","Names":["/db"],"State":"exited","Created":1700000000}
    ]"#;

    let path = socket_path("restart-backfill");
    let _daemon = FakeDocker::start(&path, CONTAINERS);

    let (tx, mut rx) = mpsc::channel::<AppEvent>(100);
    let manager = tokio::spawn(container_manager(docker_host(&path), tx));

    // The list must be the *first* container event: nothing may be inspected
    // ahead of it, or first paint is back to waiting on a round trip per row.
    let ids = wait_for(&mut rx, "the initial container list", |event| match event {
        AppEvent::ContainerInspected(key, _, _) => {
            panic!("restart count for {key:?} arrived before the container list")
        }
        AppEvent::InitialContainerList(_, list) => {
            assert!(
                list.iter()
                    .all(|c| c.restart_count.is_none() && c.started.is_none()),
                "the list should not carry restart counts it had to block on"
            );
            Some(list.iter().map(|c| c.id.clone()).collect::<Vec<_>>())
        }
        _ => None,
    })
    .await;
    assert_eq!(ids, vec!["aaaaaaaaaaaa", "bbbbbbbbbbbb"]);

    // ...and the counts land behind it, for every container.
    let mut backfilled = Vec::new();
    while backfilled.len() < ids.len() {
        let id = wait_for(&mut rx, "a backfilled restart count", |event| match event {
            AppEvent::ContainerInspected(key, count, started) => {
                assert_eq!(
                    *count,
                    Some(3),
                    "the count should come from the inspect response"
                );
                assert_eq!(
                    started.map(|s| s.to_rfc3339()).as_deref(),
                    Some("2026-10-14T09:00:01+00:00"),
                    "the start time should come from the inspect response"
                );
                Some(key.container_id.clone())
            }
            _ => None,
        })
        .await;
        backfilled.push(id);
    }
    backfilled.sort();
    assert_eq!(backfilled, ids);

    manager.abort();
}

/// A host that is unreachable from the start must not spin: the manager should
/// report it as disconnected and keep retrying rather than exiting.
#[tokio::test]
async fn container_manager_reports_disconnect_when_host_never_answers() {
    let path = socket_path("never-answers");
    dead_socket(&path);

    let (tx, mut rx) = mpsc::channel::<AppEvent>(100);
    let manager = tokio::spawn(container_manager(docker_host(&path), tx));

    wait_for(&mut rx, "HostDisconnected", |event| match event {
        AppEvent::HostDisconnected(host_id) => Some(host_id.clone()),
        _ => None,
    })
    .await;

    // Still alive and retrying rather than having returned.
    assert!(!manager.is_finished());
    manager.abort();
}

/// The manager must stop once the UI is gone instead of retrying forever.
#[tokio::test]
async fn container_manager_stops_when_event_channel_closes() {
    let path = socket_path("channel-closed");
    dead_socket(&path);

    let (tx, rx) = mpsc::channel::<AppEvent>(100);
    let host = docker_host(&path);

    // Close the channel before starting, so the manager sees a gone UI on its
    // very first check rather than racing with it.
    drop(rx);

    let manager = tokio::spawn(container_manager(host, tx));

    tokio::time::timeout(EVENT_TIMEOUT, manager)
        .await
        .expect("container manager should exit once the channel closes")
        .expect("container manager panicked");
}

/// A list the daemon rejects (a misspelled filter) can't be fixed by
/// retrying: it is reported once and the manager stops, rather than the host
/// flapping disconnected/reconnected every second.
#[tokio::test]
async fn rejected_container_list_is_reported_not_retried() {
    let path = socket_path("rejected-list");
    let _daemon = FakeDocker::start(&path, REJECTED_LIST);

    let (tx, mut rx) = mpsc::channel::<AppEvent>(100);
    let manager = tokio::spawn(container_manager(docker_host(&path), tx));

    let error = wait_for(&mut rx, "ConnectionError", |event| match event {
        AppEvent::HostDisconnected(_) => panic!("a rejected request is not a disconnect"),
        AppEvent::ConnectionError(_, error) => Some(error.clone()),
        _ => None,
    })
    .await;
    assert!(error.contains("status=runing"), "{error}");

    tokio::time::timeout(EVENT_TIMEOUT, manager)
        .await
        .expect("container manager should stop on a rejected list")
        .expect("container manager panicked");
}

/// A container listed while restarting has no stats task; when it dies it
/// must still be shown as exited.
#[tokio::test]
async fn unmonitored_container_that_dies_is_shown_exited() {
    const CONTAINERS: &str =
        r#"[{"Id":"aaaaaaaaaaaa1111","Names":["/web"],"State":"restarting","Created":1700000000}]"#;
    const EVENTS: &str = concat!(
        r#"{"Type":"container","Action":"die","Actor":{"ID":"aaaaaaaaaaaa1111"}}"#,
        "\n",
    );

    let path = socket_path("restarting-dies");
    let _daemon = FakeDocker::start_with_events(&path, CONTAINERS, EVENTS);
    let (tx, mut rx) = mpsc::channel::<AppEvent>(100);
    let manager = tokio::spawn(container_manager(docker_host(&path), tx));

    let exited = wait_for(&mut rx, "the exit", |event| match event {
        AppEvent::ContainerStateChanged(key, state) => {
            Some((key.container_id.clone(), state.clone()))
        }
        _ => None,
    })
    .await;
    assert_eq!(exited, ("aaaaaaaaaaaa".to_string(), ContainerState::Exited));

    manager.abort();
}

/// The events stream isn't filtered by name, so a container that starts is
/// checked against the filters before it is shown.
#[tokio::test]
async fn started_container_outside_the_filters_is_not_shown() {
    const MATCHING: &str =
        r#"[{"Id":"aaaaaaaaaaaa1111","Names":["/web"],"State":"exited","Created":1700000000}]"#;
    const EVENTS: &str = concat!(
        r#"{"Type":"container","Action":"start","Actor":{"ID":"cccccccccccc3333"}}"#,
        "\n",
        r#"{"Type":"container","Action":"start","Actor":{"ID":"aaaaaaaaaaaa1111"}}"#,
        "\n",
    );

    let path = socket_path("filtered-start");
    let _daemon = FakeDocker::start_with_events(&path, MATCHING, EVENTS);
    let mut host = docker_host(&path);
    host.filters = HashMap::from([("name".to_string(), vec!["eb".to_string()])]);
    let (tx, mut rx) = mpsc::channel::<AppEvent>(100);
    let manager = tokio::spawn(container_manager(host, tx));

    let created = wait_for(&mut rx, "the started container", |event| match event {
        AppEvent::ContainerCreated(container) => Some(container.id.clone()),
        _ => None,
    })
    .await;
    assert_eq!(created, "aaaaaaaaaaaa");
    manager.abort();
}
