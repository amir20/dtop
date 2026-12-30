use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::core::theme::ThemeChoice;

/// Configuration for a single Docker host
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct HostConfig {
    /// Docker host connection string (e.g., "local", "ssh://user@host")
    pub host: String,

    /// Optional display name for this host (defaults to a name derived from `host`)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// Optional Dozzle URL for this host
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dozzle: Option<String>,

    /// Optional filters for this host (e.g., ["status=running", "name=nginx"])
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<Vec<String>>,
}

/// Configuration that can be loaded from a YAML file
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct Config {
    /// Docker host(s) to connect to
    #[serde(default)]
    pub hosts: Vec<HostConfig>,

    /// Icon style to use (unicode or nerd)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icons: Option<String>,

    /// Show all containers (default shows only running containers)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub all: Option<bool>,

    /// Default sort field (uptime, name, cpu, memory)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort: Option<String>,

    /// Sort direction ("asc" or "desc")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort_direction: Option<String>,

    /// Visible columns in order
    #[serde(skip_serializing_if = "Option::is_none")]
    pub columns: Option<Vec<String>>,

    /// OSC 8 hyperlink mode for Dozzle links ("auto", "always", or "never")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hyperlinks: Option<String>,

    /// Show the system stats header above the container list (default: true)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stats_header: Option<bool>,

    /// Show app logos next to container names on terminals that support them (default: true)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_logos: Option<bool>,

    /// Lead each log line with dtop's timestamp (default: true)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamps: Option<bool>,

    /// Open Shell and Logs in a tmux or Rex pane beside dtop (default: false)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub panes: Option<bool>,

    /// Theme name in ~/.config/dtop/themes or path to a theme file, or one
    /// of each for `light` and `dark`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<ThemeChoice>,
}

impl Config {
    /// Find and load config file from the following locations (in priority order):
    /// 1. ./config.yaml or ./config.yml
    /// 2. ./.dtop.yaml or ./.dtop.yml
    /// 3. ~/.config/dtop/config.yaml or ~/.config/dtop/config.yml
    /// 4. ~/.dtop.yaml or ~/.dtop.yml
    ///
    /// Returns (Config, Option<PathBuf>) where the PathBuf is Some if a config file was found
    pub fn load_with_path() -> Result<(Self, Option<PathBuf>), Box<dyn std::error::Error>> {
        if let Some(path) = Self::find_path() {
            let contents = std::fs::read_to_string(&path)?;
            let config: Config = serde_norway::from_str(&contents)?;
            return Ok((config, Some(path)));
        }

        Ok((Config::default(), None))
    }

    /// The first config file that exists, in the order `load_with_path` searches.
    pub fn find_path() -> Option<PathBuf> {
        Self::get_config_paths()
            .into_iter()
            .find(|path| path.exists())
    }

    /// Load the config file at an explicit path (`--config`).
    ///
    /// Unlike the search in `load_with_path`, a missing file is an error: the user
    /// named it, so silently falling back to defaults would hide a typo.
    pub fn load_from(path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let contents = std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read config {}: {e}", path.display()))?;
        serde_norway::from_str(&contents)
            .map_err(|e| format!("failed to parse config {}: {e}", path.display()).into())
    }

    /// Get list of potential config file paths in priority order
    fn get_config_paths() -> Vec<PathBuf> {
        // 1. Relative paths (current directory)
        let mut paths = vec![
            PathBuf::from("config.yaml"),
            PathBuf::from("config.yml"),
            PathBuf::from(".dtop.yaml"),
            PathBuf::from(".dtop.yml"),
        ];

        // 2. ~/.config/dtop/config.{yaml,yml}
        if let Some(home) = dirs::home_dir() {
            let config_dir = home.join(".config").join("dtop");
            paths.push(config_dir.join("config.yaml"));
            paths.push(config_dir.join("config.yml"));

            // 3. ~/.dtop.{yaml,yml}
            paths.push(home.join(".dtop.yaml"));
            paths.push(home.join(".dtop.yml"));
        }

        paths
    }

    /// Merge config with command line arguments
    /// CLI args take precedence over config file values (with exceptions noted below)
    pub fn merge_with_cli_hosts(
        mut self,
        cli_hosts: Vec<String>,
        cli_default: bool,
        cli_filters: Vec<String>,
        cli_all: bool,
        cli_sort: Option<String>,
    ) -> Self {
        // Use CLI hosts if explicitly provided, OR if config file is empty
        if !cli_default || self.hosts.is_empty() {
            // Convert CLI strings to HostConfig structs
            self.hosts = cli_hosts
                .into_iter()
                .map(|host| HostConfig {
                    host,
                    name: None,
                    dozzle: None,
                    filter: if cli_filters.is_empty() {
                        None
                    } else {
                        Some(cli_filters.clone())
                    },
                })
                .collect();
        } else if !cli_filters.is_empty() {
            // Config file hosts are being used, but CLI filters override per-host filters
            for host_config in &mut self.hosts {
                host_config.filter = Some(cli_filters.clone());
            }
        }

        // CLI 'all' flag can only enable showing all containers, not disable it
        // This matches docker ps -a behavior: it's a simple boolean flag
        // If config has all: true, users must edit config or use 'a' key in UI to toggle
        if cli_all {
            self.all = Some(true);
        }
        // When cli_all is false, config value is preserved (config is not overridden)

        // CLI sort takes precedence over config sort
        // and drops the config's direction, which was saved for the config's field
        if cli_sort.is_some() {
            self.sort = cli_sort;
            self.sort_direction = None;
        }
        // When cli_sort is None, config value is preserved

        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = Config::default();
        assert!(config.hosts.is_empty());
    }

    #[test]
    fn test_merge_with_cli_hosts_uses_cli_when_provided() {
        let config = Config {
            hosts: vec![HostConfig {
                host: "ssh://user@server1".to_string(),
                name: None,
                dozzle: None,
                filter: None,
            }],
            icons: None,
            all: None,
            sort: None,
            sort_direction: None,
            columns: None,
            hyperlinks: None,
            stats_header: None,
            app_logos: None,
            panes: None,
            timestamps: None,
            theme: None,
        };

        let merged = config.merge_with_cli_hosts(
            vec!["ssh://user@server2".to_string()],
            false,
            vec![],
            false,
            None,
        );
        assert_eq!(merged.hosts.len(), 1);
        assert_eq!(merged.hosts[0].host, "ssh://user@server2");
    }

    #[test]
    fn test_merge_with_cli_hosts_uses_config_when_cli_is_default() {
        let config = Config {
            hosts: vec![HostConfig {
                host: "ssh://user@server1".to_string(),
                name: None,
                dozzle: Some("https://dozzle.example.com".to_string()),
                filter: None,
            }],
            icons: None,
            all: None,
            sort: None,
            sort_direction: None,
            columns: None,
            hyperlinks: None,
            stats_header: None,
            app_logos: None,
            panes: None,
            timestamps: None,
            theme: None,
        };

        let merged =
            config.merge_with_cli_hosts(vec!["local".to_string()], true, vec![], false, None);
        assert_eq!(merged.hosts.len(), 1);
        assert_eq!(merged.hosts[0].host, "ssh://user@server1");
        // Config file's dozzle URL is preserved
        assert_eq!(
            merged.hosts[0].dozzle.as_deref(),
            Some("https://dozzle.example.com")
        );
    }

    #[test]
    fn test_merge_with_cli_hosts_defaults_to_local() {
        let config = Config {
            hosts: vec![],
            icons: None,
            all: None,
            sort: None,
            sort_direction: None,
            columns: None,
            hyperlinks: None,
            stats_header: None,
            app_logos: None,
            panes: None,
            timestamps: None,
            theme: None,
        };

        let merged =
            config.merge_with_cli_hosts(vec!["local".to_string()], true, vec![], false, None);
        assert_eq!(merged.hosts.len(), 1);
        assert_eq!(merged.hosts[0].host, "local");
    }

    #[test]
    fn test_yaml_deserialization() {
        let yaml = r#"
hosts:
  - host: local
  - host: ssh://user@server1
  - host: ssh://user@server2:2222
"#;
        let config: Config = serde_norway::from_str(yaml).unwrap();
        assert_eq!(config.hosts.len(), 3);
        assert_eq!(config.hosts[0].host, "local");
        assert_eq!(config.hosts[1].host, "ssh://user@server1");
        assert_eq!(config.hosts[2].host, "ssh://user@server2:2222");
        assert_eq!(config.hosts[0].dozzle, None);
        assert_eq!(config.app_logos, None);
    }

    #[test]
    fn test_yaml_timestamps_off() {
        let config: Config = serde_norway::from_str("timestamps: false").unwrap();
        assert_eq!(config.timestamps, Some(false));
    }

    #[test]
    fn test_yaml_panes_on() {
        let config: Config = serde_norway::from_str("panes: true").unwrap();
        assert_eq!(config.panes, Some(true));
    }

    #[test]
    fn test_yaml_theme() {
        let config: Config = serde_norway::from_str("theme: cyberdream").unwrap();
        assert_eq!(
            config.theme,
            Some(ThemeChoice::Name("cyberdream".to_string()))
        );

        let config: Config = serde_norway::from_str("theme:\n  light: day\n  dark: night").unwrap();
        assert_eq!(
            config.theme,
            Some(ThemeChoice::Pair {
                light: "day".to_string(),
                dark: "night".to_string(),
            })
        );
    }

    #[test]
    fn test_yaml_app_logos_off() {
        let config: Config = serde_norway::from_str("app_logos: false").unwrap();
        assert_eq!(config.app_logos, Some(false));
    }

    #[test]
    fn test_yaml_deserialization_with_dozzle() {
        let yaml = r#"
hosts:
  - host: ssh://root@146.190.3.114
    dozzle: https://l.dozzle.dev/
  - host: local
"#;
        let config: Config = serde_norway::from_str(yaml).unwrap();
        assert_eq!(config.hosts.len(), 2);
        assert_eq!(config.hosts[0].host, "ssh://root@146.190.3.114");
        assert_eq!(config.hosts[1].host, "local");
        assert_eq!(
            config.hosts[0].dozzle.as_deref(),
            Some("https://l.dozzle.dev/")
        );
        assert_eq!(config.hosts[1].dozzle, None);
    }

    #[test]
    fn test_yaml_deserialization_with_name() {
        let yaml = r#"
hosts:
  - host: unix:///run/user/1000/podman/podman.sock
    name: podman
  - host: ssh://root@146.190.3.114
"#;
        let config: Config = serde_norway::from_str(yaml).unwrap();
        assert_eq!(config.hosts.len(), 2);
        assert_eq!(config.hosts[0].name.as_deref(), Some("podman"));
        assert_eq!(config.hosts[1].name, None);
    }

    #[test]
    fn test_host_config_without_dozzle() {
        let host = HostConfig {
            host: "local".to_string(),
            name: None,
            dozzle: None,
            filter: None,
        };
        assert_eq!(host.host, "local");
        assert_eq!(host.dozzle, None);
        assert_eq!(host.filter, None);
    }

    #[test]
    fn test_host_config_with_dozzle() {
        let host = HostConfig {
            host: "ssh://user@host".to_string(),
            name: None,
            dozzle: Some("https://dozzle.example.com".to_string()),
            filter: None,
        };
        assert_eq!(host.host, "ssh://user@host");
        assert_eq!(host.dozzle.as_deref(), Some("https://dozzle.example.com"));
    }

    #[test]
    fn test_merge_cli_filters_override_config() {
        let config = Config {
            hosts: vec![HostConfig {
                host: "local".to_string(),
                name: None,
                dozzle: None,
                filter: Some(vec!["status=running".to_string()]),
            }],
            icons: None,
            all: None,
            sort: None,
            sort_direction: None,
            columns: None,
            hyperlinks: None,
            stats_header: None,
            app_logos: None,
            panes: None,
            timestamps: None,
            theme: None,
        };

        let cli_filters = vec!["name=nginx".to_string()];
        let merged =
            config.merge_with_cli_hosts(vec!["local".to_string()], true, cli_filters, false, None);
        assert_eq!(merged.hosts.len(), 1);
        assert_eq!(
            merged.hosts[0].filter.as_ref().unwrap(),
            &vec!["name=nginx".to_string()]
        );
    }

    #[test]
    fn test_config_filters_preserved_when_no_cli_filters() {
        let config = Config {
            hosts: vec![HostConfig {
                host: "local".to_string(),
                name: None,
                dozzle: None,
                filter: Some(vec!["status=running".to_string()]),
            }],
            icons: None,
            all: None,
            sort: None,
            sort_direction: None,
            columns: None,
            hyperlinks: None,
            stats_header: None,
            app_logos: None,
            panes: None,
            timestamps: None,
            theme: None,
        };

        let merged =
            config.merge_with_cli_hosts(vec!["local".to_string()], true, vec![], false, None);
        assert_eq!(merged.hosts.len(), 1);
        assert_eq!(
            merged.hosts[0].filter.as_ref().unwrap(),
            &vec!["status=running".to_string()]
        );
    }

    #[test]
    fn test_cli_all_flag_overrides_config() {
        let config = Config {
            hosts: vec![HostConfig {
                host: "local".to_string(),
                name: None,
                dozzle: None,
                filter: None,
            }],
            icons: None,
            all: Some(false), // Config says false
            sort: None,
            sort_direction: None,
            columns: None,
            hyperlinks: None,
            stats_header: None,
            app_logos: None,
            panes: None,
            timestamps: None,
            theme: None,
        };

        let merged =
            config.merge_with_cli_hosts(vec!["local".to_string()], true, vec![], true, None); // CLI says true
        assert_eq!(merged.all, Some(true)); // CLI should win
    }

    #[test]
    fn test_config_all_preserved_when_cli_not_set() {
        let config = Config {
            hosts: vec![HostConfig {
                host: "local".to_string(),
                name: None,
                dozzle: None,
                filter: None,
            }],
            icons: None,
            all: Some(true), // Config says true
            sort: None,
            sort_direction: None,
            columns: None,
            hyperlinks: None,
            stats_header: None,
            app_logos: None,
            panes: None,
            timestamps: None,
            theme: None,
        };

        let merged =
            config.merge_with_cli_hosts(vec!["local".to_string()], true, vec![], false, None); // CLI not set
        assert_eq!(merged.all, Some(true)); // Config value should be preserved when CLI is false
    }

    #[test]
    fn test_all_defaults_to_none() {
        let config = Config {
            hosts: vec![HostConfig {
                host: "local".to_string(),
                name: None,
                dozzle: None,
                filter: None,
            }],
            icons: None,
            all: None, // No config value
            sort: None,
            sort_direction: None,
            columns: None,
            hyperlinks: None,
            stats_header: None,
            app_logos: None,
            panes: None,
            timestamps: None,
            theme: None,
        };

        let merged =
            config.merge_with_cli_hosts(vec!["local".to_string()], true, vec![], false, None); // CLI false
        assert_eq!(merged.all, None); // Should remain None (will default to false in main.rs)
    }

    #[test]
    fn test_cli_sort_overrides_config() {
        let config = Config {
            hosts: vec![HostConfig {
                host: "local".to_string(),
                name: None,
                dozzle: None,
                filter: None,
            }],
            icons: None,
            all: None,
            sort: Some("name".to_string()), // Config says name
            sort_direction: Some("asc".to_string()),
            columns: None,
            hyperlinks: None,
            stats_header: None,
            app_logos: None,
            panes: None,
            timestamps: None,
            theme: None,
        };

        let merged = config.merge_with_cli_hosts(
            vec!["local".to_string()],
            true,
            vec![],
            false,
            Some("cpu".to_string()), // CLI says cpu
        );
        assert_eq!(merged.sort, Some("cpu".to_string())); // CLI should win
        // The saved direction belonged to the config's field; cpu uses its own default.
        assert_eq!(merged.sort_direction, None);
    }

    #[test]
    fn test_config_sort_preserved_when_cli_not_set() {
        let config = Config {
            hosts: vec![HostConfig {
                host: "local".to_string(),
                name: None,
                dozzle: None,
                filter: None,
            }],
            icons: None,
            all: None,
            sort: Some("memory".to_string()), // Config says memory
            sort_direction: None,
            columns: None,
            hyperlinks: None,
            stats_header: None,
            app_logos: None,
            panes: None,
            timestamps: None,
            theme: None,
        };

        let merged =
            config.merge_with_cli_hosts(vec!["local".to_string()], true, vec![], false, None); // CLI not set
        assert_eq!(merged.sort, Some("memory".to_string())); // Config value should be preserved
    }

    #[test]
    fn test_yaml_deserialization_with_sort() {
        let yaml = r#"
hosts:
  - host: local
sort: cpu
"#;
        let config: Config = serde_norway::from_str(yaml).unwrap();
        assert_eq!(config.hosts.len(), 1);
        assert_eq!(config.sort, Some("cpu".to_string()));
    }

    #[test]
    fn test_yaml_deserialization_with_columns() {
        let yaml = r#"
hosts:
  - host: local
columns:
  - status
  - name
  - cpu
  - memory
"#;
        let config: Config = serde_norway::from_str(yaml).unwrap();
        assert_eq!(config.hosts.len(), 1);
        let columns = config.columns.unwrap();
        assert_eq!(columns, vec!["status", "name", "cpu", "memory"]);
    }

    #[test]
    fn test_yaml_deserialization_without_columns() {
        let yaml = r#"
hosts:
  - host: local
"#;
        let config: Config = serde_norway::from_str(yaml).unwrap();
        assert!(config.columns.is_none());
    }

    #[test]
    fn test_yaml_serialization_with_columns() {
        let config = Config {
            hosts: vec![HostConfig {
                host: "local".to_string(),
                name: None,
                dozzle: None,
                filter: None,
            }],
            icons: None,
            all: None,
            sort: None,
            sort_direction: None,
            columns: Some(vec!["name".to_string(), "cpu".to_string()]),
            hyperlinks: None,
            stats_header: None,
            app_logos: None,
            panes: None,
            timestamps: None,
            theme: None,
        };
        let yaml = serde_norway::to_string(&config).unwrap();
        assert!(yaml.contains("columns:"));
        assert!(yaml.contains("- name"));
        assert!(yaml.contains("- cpu"));
    }

    #[test]
    fn test_yaml_deserialization_with_sort_direction() {
        let yaml = r#"
hosts:
  - host: local
sort: cpu
sort_direction: asc
"#;
        let config: Config = serde_norway::from_str(yaml).unwrap();
        assert_eq!(config.sort, Some("cpu".to_string()));
        assert_eq!(config.sort_direction, Some("asc".to_string()));
    }

    #[test]
    fn test_yaml_serialization_with_sort_direction() {
        let config = Config {
            hosts: vec![HostConfig {
                host: "local".to_string(),
                name: None,
                dozzle: None,
                filter: None,
            }],
            icons: None,
            all: None,
            sort: Some("memory".to_string()),
            sort_direction: Some("desc".to_string()),
            columns: None,
            hyperlinks: None,
            stats_header: None,
            app_logos: None,
            panes: None,
            timestamps: None,
            theme: None,
        };
        let yaml = serde_norway::to_string(&config).unwrap();
        assert!(yaml.contains("sort: memory"));
        assert!(yaml.contains("sort_direction: desc"));
    }

    #[test]
    fn test_load_from_explicit_path() {
        let path =
            std::env::temp_dir().join(format!("dtop-config-test-{}.yml", std::process::id()));
        std::fs::write(&path, "hosts:\n  - host: ssh://user@server1\nsort: name\n").unwrap();
        let config = Config::load_from(&path);
        std::fs::remove_file(&path).unwrap();

        let config = config.unwrap();
        assert_eq!(config.hosts[0].host, "ssh://user@server1");
        assert_eq!(config.sort, Some("name".to_string()));
    }

    #[test]
    fn test_load_from_missing_path_errors_with_path() {
        let path = std::env::temp_dir().join("dtop-config-test-does-not-exist.yml");
        let err = Config::load_from(&path).unwrap_err().to_string();
        assert!(err.contains("dtop-config-test-does-not-exist.yml"), "{err}");
    }

    #[test]
    fn test_load_from_invalid_yaml_errors_with_path() {
        let path = std::env::temp_dir().join(format!("dtop-config-bad-{}.yml", std::process::id()));
        std::fs::write(&path, "hosts: [unterminated\n").unwrap();
        let err = Config::load_from(&path)
            .map(|_| ())
            .unwrap_err()
            .to_string();
        std::fs::remove_file(&path).unwrap();
        assert!(err.contains("failed to parse config"), "{err}");
    }
}
