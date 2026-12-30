use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use tokio::sync::mpsc;
use url::Url;

use crate::cli::config::{Config, HostConfig};
use crate::cli::filters::parse_filters;
use crate::core::types::AppEvent;
use crate::docker::connection::{
    DockerHost, connect_docker_with_runner, container_manager, is_local_spec,
};
use crate::docker::remote_stats::spawn_for_host;

/// Backoff between attempts on a host that didn't answer at startup. Slower than
/// for a dropped host: this one may be off for days, and every SSH attempt is a
/// new login on the server.
const INITIAL_RETRY_DELAY: Duration = Duration::from_secs(2);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(60);

/// Result of establishing connections to Docker hosts
pub struct ConnectionResult {
    /// The first successfully connected host
    pub first_host: DockerHost,
    /// Receiver for additional hosts that connect after the first
    pub remaining_rx: mpsc::Receiver<DockerHost>,
}

/// Establishes connections to all configured Docker hosts in parallel.
/// Returns as soon as the first host connects successfully.
/// Remaining connections continue in the background, and hosts that didn't answer
/// are retried there. Fails when no host answers its first attempt.
pub async fn establish_connections(
    config: &Config,
    event_tx: mpsc::Sender<AppEvent>,
) -> Result<ConnectionResult, Box<dyn std::error::Error>> {
    check_unique_host_ids(&config.hosts)?;
    let total_hosts = config.hosts.len();

    // Create a channel for receiving successful connections
    let (conn_tx, mut conn_rx) = mpsc::channel::<DockerHost>(total_hosts);

    // Hosts that connect after the first, right away or on a retry
    let (remaining_tx, remaining_rx) = mpsc::channel::<DockerHost>(total_hosts);

    // Spawn all connection attempts in parallel
    let connection_handles: Vec<_> = config
        .hosts
        .iter()
        .map(|host_config| {
            let host_config = host_config.clone();
            let conn_tx = conn_tx.clone();
            let remaining_tx = remaining_tx.clone();
            let error_tx = event_tx.clone();

            tokio::spawn(async move {
                match connect_and_verify_host(&host_config).await {
                    Ok(docker_host) => {
                        let _ = conn_tx.send(docker_host).await;
                    }
                    Err(e) => {
                        use tracing::error;
                        error!("{}", e);

                        // Create host_id for the error event
                        let host_id = host_display_id(&host_config);

                        // Send error event to UI
                        let _ = error_tx
                            .send(AppEvent::ConnectionError(host_id, e.clone()))
                            .await;

                        if total_hosts == 1 {
                            eprintln!("Failed to connect to Docker host: {e:?}");
                        }

                        // With no attempt left to wait for, startup fails
                        // instead of waiting for a retry
                        drop(conn_tx);
                        if is_worth_retrying(&e) {
                            retry_host(&host_config, &error_tx, &remaining_tx).await;
                        }
                    }
                }
            })
        })
        .collect();

    // Drop the original sender so the channel closes when all tasks complete
    drop(conn_tx);

    // Try to get the first connection with a reasonable timeout
    let first_host = match tokio::time::timeout(Duration::from_secs(30), conn_rx.recv()).await {
        Ok(Some(docker_host)) => {
            use tracing::debug;

            if total_hosts > 1 {
                debug!("Connected to host 1/{}, starting UI...", total_hosts);
            }

            docker_host
        }
        Ok(None) => {
            // Channel closed without any connections
            return Err("Failed to connect to any Docker hosts. Please check your configuration and connection settings. Set DEBUG=1 to see detailed logs in debug.log".into());
        }
        Err(_) => {
            // Timeout waiting for first connection
            return Err("Timeout waiting for Docker host connections (30s). Please check your network and Docker daemon status.".into());
        }
    };

    // Spawn task to collect remaining connections and forward them
    tokio::spawn(async move {
        use tracing::debug;
        let mut remaining_count = 1; // Already got one

        while let Some(docker_host) = conn_rx.recv().await {
            let _ = remaining_tx.send(docker_host).await;
            remaining_count += 1;
            if total_hosts > 1 {
                debug!("Connected to host {}/{}", remaining_count, total_hosts);
            }
        }

        // Wait for all connection attempts to complete
        for handle in connection_handles {
            let _ = handle.await;
        }
    });

    Ok(ConnectionResult {
        first_host,
        remaining_rx,
    })
}

/// Whether a failed connection may work later. A rejected login or a bad filter
/// won't, and repeated failed logins can get this machine banned by the server.
fn is_worth_retrying(error: &str) -> bool {
    ![
        "Failed to parse filters",
        // With the parenthesis: macOS also says "Permission denied" for an
        // unreachable network
        "Permission denied (",
        "Too many authentication failures",
        "Host key verification failed",
    ]
    .iter()
    .any(|permanent| error.contains(permanent))
}

/// Keeps trying a host that didn't answer at startup, until it connects, fails
/// for good, or the UI is gone.
async fn retry_host(
    host_config: &HostConfig,
    event_tx: &mpsc::Sender<AppEvent>,
    remaining_tx: &mpsc::Sender<DockerHost>,
) {
    let host_id = host_display_id(host_config);
    // Shows the host as being retried until its `HostConnected`
    let _ = event_tx
        .send(AppEvent::HostDisconnected(host_id.clone()))
        .await;

    let mut delay = INITIAL_RETRY_DELAY;
    loop {
        tokio::time::sleep(delay).await;
        if event_tx.is_closed() {
            return;
        }
        match connect_and_verify_host(host_config).await {
            Ok(docker_host) => {
                let _ = remaining_tx.send(docker_host).await;
                return;
            }
            Err(e) if is_worth_retrying(&e) => tracing::debug!("{e}"),
            Err(e) => {
                tracing::error!("{e}");
                let _ = event_tx
                    .send(AppEvent::HostReconnected(host_id.clone()))
                    .await;
                let _ = event_tx.send(AppEvent::ConnectionError(host_id, e)).await;
                return;
            }
        }
        delay = (delay * 2).min(MAX_RETRY_DELAY);
    }
}

/// Spawns background task to handle remaining host connections
pub fn spawn_remaining_connections_handler(
    mut remaining_rx: mpsc::Receiver<DockerHost>,
    event_tx: mpsc::Sender<AppEvent>,
    header_visible: Arc<AtomicBool>,
) {
    tokio::spawn(async move {
        while let Some(docker_host) = remaining_rx.recv().await {
            spawn_for_host(&docker_host, &event_tx, &header_visible);

            // Send HostConnected event so AppState can track this host for log streaming
            let _ = event_tx
                .send(AppEvent::HostConnected(docker_host.clone()))
                .await;

            // Spawn container manager for this host
            let tx_clone = event_tx.clone();
            tokio::spawn(async move {
                container_manager(docker_host, tx_clone).await;
            });
        }
    });
}

/// Connects to a Docker host and verifies the connection works
/// Returns Ok(DockerHost) if successful, Err with details if connection fails
pub async fn connect_and_verify_host(host_config: &HostConfig) -> Result<DockerHost, String> {
    use tracing::debug;

    let host_spec = &host_config.host;

    debug!("Attempting to connect to host: {}", host_spec);

    // Attempt to connect
    let (docker, ssh) = connect_docker_with_runner(host_spec)
        .map_err(|e| format!("Failed to create Docker client for host '{host_spec}': {e}"))?;

    debug!("Successfully created Docker client for host: {}", host_spec);

    // Parse filters if provided
    let filters = if let Some(ref filter_list) = host_config.filter {
        parse_filters(filter_list)
            .map_err(|e| format!("Failed to parse filters for host '{host_spec}': {e}"))?
    } else {
        HashMap::new()
    };

    // Verify the connection works by agreeing on an API version, with a timeout.
    // Bollard sends the version a client was created with as a `/vX.Y` path prefix,
    // and a daemon older than bollard's default rejects every such request.
    debug!("Negotiating API version with host: {}", host_spec);
    let connect_timeout = Duration::from_secs(10);

    match tokio::time::timeout(connect_timeout, docker.negotiate_version()).await {
        Ok(Ok(docker)) => {
            debug!(
                "Connected to Docker daemon at host: {} (API {})",
                host_spec,
                docker.client_version()
            );
            Ok(DockerHost::new(
                host_display_id(host_config),
                docker,
                host_config.dozzle.clone(),
                filters,
                is_local_spec(host_spec),
            )
            .with_ssh(ssh)
            .with_spec(host_spec))
        }
        Ok(Err(e)) => {
            debug!("Connection error details: {:?}", e);
            debug!("Error source chain:");
            for (level, err) in std::iter::successors(std::error::Error::source(&e), |e| {
                std::error::Error::source(*e)
            })
            .enumerate()
            {
                debug!("  Level {}: {}", level + 1, err);
            }
            // The outer error only says that connecting failed; the innermost says why
            let mut message =
                format!("Docker daemon connection failed for host '{host_spec}': {e}");
            if let Some(cause) = std::iter::successors(std::error::Error::source(&e), |e| {
                std::error::Error::source(*e)
            })
            .last()
            .map(ToString::to_string)
            .filter(|cause| !message.contains(cause.as_str()))
            {
                message = format!("{message}: {cause}");
            }
            Err(message)
        }
        Err(_) => Err(format!(
            "Docker daemon connection timeout for host '{host_spec}' (>10s)"
        )),
    }
}

/// Returns the configured display name for a host, falling back to one derived from its spec.
pub fn host_display_id(host_config: &HostConfig) -> String {
    match host_config.name.as_deref().map(str::trim) {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => create_host_id(&host_config.host),
    }
}

/// Rejects configs where two hosts get the same id. Everything is keyed by host id,
/// so two such hosts would be merged: one's containers would replace the other's,
/// and actions on them could reach the wrong daemon.
pub(crate) fn check_unique_host_ids(hosts: &[HostConfig]) -> Result<(), String> {
    let mut seen = HashMap::with_capacity(hosts.len());
    for host in hosts {
        if let Some(other) = seen.insert(host_display_id(host), &host.host) {
            return Err(format!(
                "Hosts '{other}' and '{}' share the id '{}'. Give one of them a different `name` in the config file.",
                host.host,
                host_display_id(host)
            ));
        }
    }
    Ok(())
}

/// Creates a unique host identifier from the host specification.
/// For SSH URLs, includes the username to distinguish `ssh://root@server` from `ssh://deploy@server`.
pub fn create_host_id(host_spec: &str) -> String {
    if host_spec == "local" {
        "local".to_string()
    } else if let Ok(url) = Url::parse(host_spec) {
        let host = url.host_str().unwrap_or(host_spec);
        let username = url.username();
        if !username.is_empty() {
            format!("{username}@{host}")
        } else {
            host.to_string()
        }
    } else {
        host_spec.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A daemon that speaks API 1.44 at most
    async fn serve_old_daemon(listener: tokio::net::TcpListener) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
            }
            let request = String::from_utf8(request).unwrap();
            let (status, body) = match request.split_whitespace().nth(1).unwrap() {
                "/version" => ("200 OK", r#"{"ApiVersion":"1.44"}"#),
                "/v1.44/_ping" => ("200 OK", "OK"),
                _ => (
                    "400 Bad Request",
                    r#"{"message":"client version is too new"}"#,
                ),
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        }
    }

    /// A host that is down at startup joins once it answers
    #[tokio::test]
    async fn host_down_at_startup_connects_later() {
        let up = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let down = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (up_addr, down_addr) = (up.local_addr().unwrap(), down.local_addr().unwrap());
        drop(down);
        tokio::spawn(serve_old_daemon(up));

        let host = |addr, name: &str| HostConfig {
            host: format!("tcp://{addr}"),
            name: Some(name.to_string()),
            dozzle: None,
            filter: None,
        };
        let config = Config {
            hosts: vec![host(up_addr, "up"), host(down_addr, "down")],
            ..Default::default()
        };
        let (tx, mut rx) = mpsc::channel(100);
        let mut result = establish_connections(&config, tx).await.unwrap();
        assert_eq!(result.first_host.host_id, "up");

        let wait = Duration::from_secs(20);
        loop {
            match tokio::time::timeout(wait, rx.recv()).await.unwrap() {
                Some(AppEvent::HostDisconnected(id)) => break assert_eq!(id, "down"),
                Some(_) => {}
                None => panic!("the host was given up on"),
            }
        }

        let listener = tokio::net::TcpListener::bind(down_addr).await.unwrap();
        tokio::spawn(serve_old_daemon(listener));
        let late = tokio::time::timeout(wait, result.remaining_rx.recv()).await;
        assert_eq!(late.unwrap().unwrap().host_id, "down");
    }

    #[test]
    fn rejected_logins_are_not_retried() {
        assert!(is_worth_retrying("connection failed: Connection refused"));
        assert!(is_worth_retrying(
            "connect to host nas port 22: Permission denied"
        ));
        for rejected in [
            "me@nas: Permission denied (publickey).",
            "Received disconnect from 10.0.0.2 port 22:2: Too many authentication failures",
        ] {
            assert!(!is_worth_retrying(rejected), "{rejected}");
        }
    }

    /// A daemon older than bollard's default API version answers 400 to any
    /// request with a newer `/vX.Y` prefix, so the client must negotiate down.
    #[tokio::test]
    async fn connects_to_a_daemon_older_than_bollard() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let daemon = tokio::spawn(serve_old_daemon(listener));

        let host = connect_and_verify_host(&HostConfig {
            host: format!("tcp://{addr}"),
            name: None,
            dozzle: None,
            filter: None,
        })
        .await
        .expect("connect to an older daemon");
        host.docker.ping().await.expect("later requests work too");
        daemon.abort();
    }

    #[test]
    fn test_host_display_id_prefers_name() {
        let mut host = HostConfig {
            host: "ssh://root@146.190.3.114".to_string(),
            name: Some("prod".to_string()),
            dozzle: None,
            filter: None,
        };
        assert_eq!(host_display_id(&host), "prod");

        // Blank names fall back to the id derived from the host spec
        host.name = Some("  ".to_string());
        assert_eq!(host_display_id(&host), "root@146.190.3.114");
        host.name = None;
        assert_eq!(host_display_id(&host), "root@146.190.3.114");
    }

    #[test]
    fn test_duplicate_host_ids_are_rejected() {
        let host = |spec: &str, name: Option<&str>| HostConfig {
            host: spec.to_string(),
            name: name.map(str::to_string),
            dozzle: None,
            filter: None,
        };

        assert!(
            check_unique_host_ids(&[
                host("local", None),
                host("unix:///run/podman.sock", Some("podman")),
            ])
            .is_ok()
        );
        // A name can collide with another host's derived id
        let err =
            check_unique_host_ids(&[host("local", None), host("ssh://root@box", Some("local"))])
                .unwrap_err();
        assert!(err.contains("share the id 'local'"), "{err}");
        // Or with another name
        assert!(
            check_unique_host_ids(&[
                host("ssh://a@one", Some("prod")),
                host("ssh://b@two", Some("prod")),
            ])
            .is_err()
        );
    }
}
