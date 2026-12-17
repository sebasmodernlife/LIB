pub mod docker;

use std::str::FromStr;

use async_trait::async_trait;

use crate::error::LibError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeKind {
    Docker,
    Podman,
}

impl FromStr for RuntimeKind {
    type Err = LibError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "docker" => Ok(Self::Docker),
            "podman" => Err(LibError::Runtime(
                "Podman runtime is planned for Phase 2; only 'docker' is supported in MVP"
                    .to_string(),
            )),
            other => Err(LibError::Runtime(format!(
                "Unsupported container runtime '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ContainerSpec {
    pub name: String,
    pub image: String,
    pub host: String,
    pub host_port: u16,
    pub user: String,
    pub password: String,
    pub database: String,
}

#[derive(Debug, Clone)]
pub struct ContainerInfo {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub status: ContainerStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerStatus {
    Running,
    Stopped,
    Missing,
}

#[async_trait]
pub trait ContainerRuntime: Send + Sync {
    fn runtime_kind(&self) -> RuntimeKind;
    async fn is_available(&self) -> Result<(), LibError>;
    async fn ensure_postgres(&self, spec: &ContainerSpec) -> Result<ContainerInfo, LibError>;
    async fn inspect(&self, name_or_id: &str) -> Result<Option<ContainerInfo>, LibError>;
    async fn wait_ready(
        &self,
        name_or_id: &str,
        user: &str,
        database: &str,
        timeout_secs: u64,
    ) -> Result<(), LibError>;
    async fn start(&self, name_or_id: &str) -> Result<(), LibError>;
    async fn stop(&self, name_or_id: &str) -> Result<(), LibError>;
    async fn remove(&self, name_or_id: &str) -> Result<(), LibError>;
    async fn status(&self, name_or_id: &str) -> Result<ContainerStatus, LibError>;
}

pub fn create_runtime(kind: &str) -> Result<Box<dyn ContainerRuntime>, LibError> {
    match RuntimeKind::from_str(kind)? {
        RuntimeKind::Docker => Ok(Box::new(docker::DockerRuntime)),
        RuntimeKind::Podman => unreachable!("Podman rejected in RuntimeKind::from_str for MVP"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_kind_accepts_docker_and_defers_podman() {
        assert_eq!(RuntimeKind::from_str("docker").unwrap(), RuntimeKind::Docker);
        let err = RuntimeKind::from_str("podman").unwrap_err();
        assert!(err.to_string().contains("Phase 2"));
    }
}
