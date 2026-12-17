use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::process::Command;

use crate::error::LibError;
use crate::runtime::{ContainerInfo, ContainerRuntime, ContainerSpec, ContainerStatus, RuntimeKind};

#[derive(Debug, Default)]
pub struct DockerRuntime;

impl DockerRuntime {
    async fn run_docker(&self, args: &[&str]) -> Result<std::process::Output, LibError> {
        Command::new("docker").args(args).output().await.map_err(|e| {
            LibError::Runtime(format!("Failed to execute 'docker {}': {e}", args.join(" ")))
        })
    }

    async fn mapped_port(&self, name_or_id: &str) -> Option<(String, u16)> {
        let out = self.run_docker(&["port", name_or_id, "5432/tcp"]).await.ok()?;
        if !out.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        let first_line = stdout.lines().next()?.trim();
        let (host_part, port_part) = first_line.rsplit_once(':')?;
        let port = port_part.parse::<u16>().ok()?;
        let host = if host_part == "0.0.0.0" || host_part.is_empty() {
            "127.0.0.1".to_string()
        } else {
            host_part.trim_matches(|c| c == '[' || c == ']').to_string()
        };
        Some((host, port))
    }
}

#[async_trait]
impl ContainerRuntime for DockerRuntime {
    fn runtime_kind(&self) -> RuntimeKind {
        RuntimeKind::Docker
    }

    async fn is_available(&self) -> Result<(), LibError> {
        let out = self
            .run_docker(&["info", "--format", "{{.ServerVersion}}"])
            .await?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(LibError::Runtime(format!(
                "Docker daemon is not available: {}",
                stderr.trim()
            )));
        }
        Ok(())
    }

    async fn inspect(&self, name_or_id: &str) -> Result<Option<ContainerInfo>, LibError> {
        let out = self
            .run_docker(&[
                "inspect",
                "--format",
                "{{.Id}}|{{.Name}}|{{.State.Running}}",
                name_or_id,
            ])
            .await?;

        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            if stderr.to_ascii_lowercase().contains("no such") {
                return Ok(None);
            }
            return Err(LibError::Runtime(format!(
                "Failed to inspect container '{name_or_id}': {}",
                stderr.trim()
            )));
        }

        let line = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let parts: Vec<&str> = line.split('|').collect();
        if parts.len() != 3 {
            return Err(LibError::Runtime(format!(
                "Unexpected docker inspect output: '{line}'"
            )));
        }

        let id = parts[0].to_string();
        let name = parts[1].trim_start_matches('/').to_string();
        let running = parts[2] == "true";
        let status = if running {
            ContainerStatus::Running
        } else {
            ContainerStatus::Stopped
        };

        let (host, port) = if running {
            self.mapped_port(&id)
                .await
                .unwrap_or_else(|| ("127.0.0.1".to_string(), 5432))
        } else {
            ("127.0.0.1".to_string(), 5432)
        };

        Ok(Some(ContainerInfo {
            id,
            name,
            host,
            port,
            status,
        }))
    }

    async fn wait_ready(
        &self,
        name_or_id: &str,
        user: &str,
        database: &str,
        timeout_secs: u64,
    ) -> Result<(), LibError> {
        let deadline = Instant::now() + Duration::from_secs(timeout_secs);
        loop {
            let out = self
                .run_docker(&["exec", name_or_id, "pg_isready", "-U", user, "-d", database])
                .await?;
            if out.status.success() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                let stderr = String::from_utf8_lossy(&out.stderr);
                return Err(LibError::Runtime(format!(
                    "Timed out waiting for PostgreSQL in '{name_or_id}' to become ready: {}",
                    stderr.trim()
                )));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    async fn ensure_postgres(&self, spec: &ContainerSpec) -> Result<ContainerInfo, LibError> {
        if let Some(existing) = self.inspect(&spec.name).await? {
            if existing.status == ContainerStatus::Stopped {
                self.start(&existing.id).await?;
            }
            self.wait_ready(&spec.name, &spec.user, &spec.database, 30)
                .await?;
            let refreshed = self.inspect(&spec.name).await?.ok_or_else(|| {
                LibError::Runtime(format!("Container '{}' disappeared after start", spec.name))
            })?;
            return Ok(refreshed);
        }

        let port_mapping = format!("{}:{}:5432", spec.host, spec.host_port);
        let env_user = format!("POSTGRES_USER={}", spec.user);
        let env_pass = format!("POSTGRES_PASSWORD={}", spec.password);
        let env_db = format!("POSTGRES_DB={}", spec.database);

        let out = self
            .run_docker(&[
                "run",
                "-d",
                "--name",
                &spec.name,
                "-e",
                &env_user,
                "-e",
                &env_pass,
                "-e",
                &env_db,
                "-p",
                &port_mapping,
                &spec.image,
            ])
            .await?;

        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(LibError::Runtime(format!(
                "Failed to create PostgreSQL container '{}': {}",
                spec.name,
                stderr.trim()
            )));
        }

        self.wait_ready(&spec.name, &spec.user, &spec.database, 45)
            .await?;

        self.inspect(&spec.name).await?.ok_or_else(|| {
            LibError::Runtime(format!(
                "Container '{}' created but could not be inspected",
                spec.name
            ))
        })
    }

    async fn start(&self, name_or_id: &str) -> Result<(), LibError> {
        let out = self.run_docker(&["start", name_or_id]).await?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(LibError::Runtime(format!(
                "Failed to start container '{name_or_id}': {}",
                stderr.trim()
            )));
        }
        Ok(())
    }

    async fn stop(&self, name_or_id: &str) -> Result<(), LibError> {
        let out = self.run_docker(&["stop", name_or_id]).await?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(LibError::Runtime(format!(
                "Failed to stop container '{name_or_id}': {}",
                stderr.trim()
            )));
        }
        Ok(())
    }

    async fn remove(&self, name_or_id: &str) -> Result<(), LibError> {
        let out = self.run_docker(&["rm", "-f", name_or_id]).await?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(LibError::Runtime(format!(
                "Failed to remove container '{name_or_id}': {}",
                stderr.trim()
            )));
        }
        Ok(())
    }

    async fn status(&self, name_or_id: &str) -> Result<ContainerStatus, LibError> {
        Ok(self
            .inspect(name_or_id)
            .await?
            .map(|i| i.status)
            .unwrap_or(ContainerStatus::Missing))
    }
}
