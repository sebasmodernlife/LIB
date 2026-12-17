use std::net::SocketAddr;
use std::path::Path;

use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::LibError;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibConfig {
    pub project: ProjectConfig,
    pub remote: RemoteConfig,
    #[serde(default)]
    pub local: LocalConfig,
    #[serde(default)]
    pub proxy: ProxyConfig,
    #[serde(default)]
    pub preseed: PreseedConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectConfig {
    pub name: String,
    #[serde(default = "default_branch")]
    pub default_branch: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteConfig {
    pub connection_url: String,
    #[serde(default = "default_true")]
    pub read_only_enforced: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalConfig {
    #[serde(default = "default_runtime")]
    pub runtime: String,
    #[serde(default = "default_postgres_image")]
    pub postgres_image: String,
    pub container_name: Option<String>,
    #[serde(default = "default_local_host")]
    pub host: String,
    #[serde(default = "default_local_port")]
    pub port: u16,
    #[serde(default = "default_local_user")]
    pub user: String,
    #[serde(default = "default_local_password")]
    pub password: String,
    #[serde(default = "default_local_database")]
    pub database: String,
}

impl Default for LocalConfig {
    fn default() -> Self {
        Self {
            runtime: default_runtime(),
            postgres_image: default_postgres_image(),
            container_name: None,
            host: default_local_host(),
            port: default_local_port(),
            user: default_local_user(),
            password: default_local_password(),
            database: default_local_database(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProxyConfig {
    #[serde(default = "default_listen_addr")]
    pub listen_addr: String,
    #[serde(default = "default_select_limit")]
    pub default_select_limit: u64,
    #[serde(default = "default_true")]
    pub enable_lazy_hydration: bool,
    #[serde(default = "default_max_fk_depth")]
    pub max_fk_depth: u8,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            listen_addr: default_listen_addr(),
            default_select_limit: default_select_limit(),
            enable_lazy_hydration: true,
            max_fk_depth: default_max_fk_depth(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PreseedConfig {
    #[serde(default)]
    pub tables: Vec<PreseedTable>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreseedTable {
    pub name: String,
    #[serde(default = "default_select_limit")]
    pub limit: u64,
}

fn default_branch() -> String {
    "main".to_string()
}

fn default_true() -> bool {
    true
}

fn default_runtime() -> String {
    "docker".to_string()
}

fn default_postgres_image() -> String {
    "postgres:16-alpine".to_string()
}

fn default_local_host() -> String {
    "127.0.0.1".to_string()
}

fn default_local_port() -> u16 {
    5434
}

fn default_local_user() -> String {
    "lib_local".to_string()
}

fn default_local_password() -> String {
    "lib_password".to_string()
}

fn default_local_database() -> String {
    "app_local".to_string()
}

fn default_listen_addr() -> String {
    "127.0.0.1:5439".to_string()
}

fn default_select_limit() -> u64 {
    100
}

fn default_max_fk_depth() -> u8 {
    5
}

impl LibConfig {
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, LibError> {
        let path = path.as_ref();
        let raw = std::fs::read_to_string(path).map_err(|e| {
            LibError::Config(format!("Failed to read config '{}': {e}", path.display()))
        })?;
        Self::from_toml_str(&raw)
    }

    pub fn from_toml_str(raw: &str) -> Result<Self, LibError> {
        let cfg: Self = toml::from_str(raw)
            .map_err(|e| LibError::Config(format!("Invalid lib.toml syntax: {e}")))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), LibError> {
        if self.project.name.trim().is_empty() || self.project.name.contains(char::is_whitespace) {
            return Err(LibError::Config(
                "project.name must be non-empty and contain no whitespace".to_string(),
            ));
        }

        let parsed_url = Url::parse(&self.remote.connection_url).map_err(|e| {
            LibError::Config(format!("remote.connection_url is not a valid URL: {e}"))
        })?;
        if parsed_url.scheme() != "postgres" && parsed_url.scheme() != "postgresql" {
            return Err(LibError::Config(
                "remote.connection_url must use postgres:// or postgresql:// scheme".to_string(),
            ));
        }

        if self.local.runtime != "docker" {
            return Err(LibError::Config(format!(
                "local.runtime '{}' is not supported in MVP (only 'docker' is supported)",
                self.local.runtime
            )));
        }

        let proxy_addr: SocketAddr = self.proxy.listen_addr.parse().map_err(|e| {
            LibError::Config(format!("proxy.listen_addr must be a valid SocketAddr: {e}"))
        })?;
        if proxy_addr.port() == self.local.port {
            return Err(LibError::Config(format!(
                "proxy.listen_addr port ({}) cannot collide with local.port ({})",
                proxy_addr.port(),
                self.local.port
            )));
        }

        if !(1..=20).contains(&self.proxy.max_fk_depth) {
            return Err(LibError::Config(
                "proxy.max_fk_depth must be between 1 and 20".to_string(),
            ));
        }

        for table in &self.preseed.tables {
            if table.name.trim().is_empty() {
                return Err(LibError::Config(
                    "preseed.tables entries must have a non-empty name".to_string(),
                ));
            }
        }

        Ok(())
    }

    pub fn resolved_container_name(&self) -> String {
        self.local
            .container_name
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("lib-{}", self.project.name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_example_toml_successfully() {
        let example = include_str!("../../lib.example.toml");
        let cfg = LibConfig::from_toml_str(example).expect("lib.example.toml should be valid");
        assert_eq!(cfg.project.name, "app-local-dev");
        assert_eq!(cfg.local.runtime, "docker");
        assert_eq!(cfg.proxy.default_select_limit, 100);
        assert_eq!(cfg.preseed.tables.len(), 2);
    }

    #[test]
    fn rejects_port_collision_between_proxy_and_local() {
        let raw = r#"
[project]
name = "demo"
[remote]
connection_url = "postgres://u:p@localhost:5433/db"
[local]
port = 5439
[proxy]
listen_addr = "127.0.0.1:5439"
"#;
        let err = LibConfig::from_toml_str(raw).unwrap_err();
        assert!(err.to_string().contains("collide"));
    }
}
