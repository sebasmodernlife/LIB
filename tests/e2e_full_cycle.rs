use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use tokio_postgres::NoTls;

struct FullCycleCleanup {
    containers: Vec<String>,
    temp_dir: PathBuf,
    proxy_child: Option<Child>,
}

impl Drop for FullCycleCleanup {
    fn drop(&mut self) {
        if let Some(mut child) = self.proxy_child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        for c in &self.containers {
            let _ = Command::new("docker").args(["rm", "-f", c]).output();
        }
        let _ = std::fs::remove_dir_all(&self.temp_dir);
    }
}

#[tokio::test]
#[ignore = "requires docker-compose.test.yml (pg-remote-qa on 5433) and Docker daemon"]
async fn e2e_full_mvp_lifecycle_over_docker() {
    let bin = env!("CARGO_BIN_EXE_lib");
    let pid = std::process::id();
    let base_container = format!("lib-e2e-full-{pid}");
    let feat_container = format!("{base_container}-feat-e2e");
    let temp_dir = std::env::temp_dir().join(format!("lib_e2e_full_{pid}"));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();

    let mut cleanup = FullCycleCleanup {
        containers: vec![base_container.clone(), feat_container.clone()],
        temp_dir: temp_dir.clone(),
        proxy_child: None,
    };

    // 1. --help with ASCII banner
    let help_out = Command::new(bin)
        .arg("--help")
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    assert!(help_out.status.success());
    let expected_banner = include_str!("../assets/banner.txt");
    assert!(String::from_utf8_lossy(&help_out.stdout).contains(expected_banner.trim()));

    // Write lib.toml for full cycle
    let config_path = temp_dir.join("lib.toml");
    let cfg_str = config_path.to_str().unwrap().to_string();
    let proxy_port = 5459_u16;
    let toml_content = format!(
        r#"
[project]
name = "e2e-full"
default_branch = "main"

[remote]
connection_url = "postgres://lib_readonly:readonly_pass@127.0.0.1:5433/app_qa"
read_only_enforced = true

[local]
runtime = "docker"
postgres_image = "postgres:16-alpine"
container_name = "{base_container}"
host = "127.0.0.1"
port = 5450
user = "lib_local"
password = "lib_password"
database = "app_local"

[proxy]
listen_addr = "127.0.0.1:{proxy_port}"
default_select_limit = 100
enable_lazy_hydration = true
max_fk_depth = 5

[preseed]
tables = [
  {{ name = "countries", limit = 50 }},
  {{ name = "categories", limit = 50 }}
]
"#
    );
    std::fs::write(&config_path, toml_content).unwrap();

    // 2. lib init
    let init_out = Command::new(bin)
        .args(["--config", &cfg_str, "init"])
        .output()
        .unwrap();
    assert!(
        init_out.status.success(),
        "lib init failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );
    assert!(String::from_utf8_lossy(&init_out.stdout).contains("Branch: main"));

    // 3. lib credentials / creds
    let creds_out = Command::new(bin)
        .args(["--config", &cfg_str, "creds", "--format", "uri"])
        .output()
        .unwrap();
    assert!(creds_out.status.success());
    let proxy_uri = String::from_utf8_lossy(&creds_out.stdout).trim().to_string();
    assert_eq!(
        proxy_uri,
        format!("postgres://lib_local:lib_password@127.0.0.1:{proxy_port}/app_local")
    );

    // 4. lib preseed
    let preseed_out = Command::new(bin)
        .args(["--config", &cfg_str, "preseed"])
        .output()
        .unwrap();
    assert!(preseed_out.status.success());
    assert!(String::from_utf8_lossy(&preseed_out.stdout).contains("countries"));

    // 5. lib branch feat/e2e
    let branch_out = Command::new(bin)
        .args(["--config", &cfg_str, "branch", "feat/e2e"])
        .output()
        .unwrap();
    assert!(
        branch_out.status.success(),
        "lib branch failed: {}",
        String::from_utf8_lossy(&branch_out.stderr)
    );
    assert!(String::from_utf8_lossy(&branch_out.stdout).contains("Branch: feat/e2e"));

    // 6. Start `lib up` proxy in background
    let proxy_child = Command::new(bin)
        .args(["--config", &cfg_str, "up"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn lib up");
    cleanup.proxy_child = Some(proxy_child);

    // Wait briefly for proxy TCP listener to bind
    let mut connected = None;
    for _ in 0..20 {
        if let Ok(pair) = tokio_postgres::connect(&proxy_uri, NoTls).await {
            connected = Some(pair);
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    let (client, conn) = connected.expect("failed to connect to lib up proxy");
    tokio::spawn(async move {
        let _ = conn.await;
    });

    // Cache-miss SELECT through proxy
    let msgs = client
        .simple_query("SELECT id, user_id, status FROM orders WHERE id = 220")
        .await
        .expect("cache-miss query failed");
    let rows: Vec<_> = msgs
        .iter()
        .filter_map(|m| match m {
            tokio_postgres::SimpleQueryMessage::Row(r) => Some(r),
            _ => None,
        })
        .collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get("id"), Some("220"));

    // DDL + DML through proxy (recorded in query_log)
    client
        .simple_query("CREATE TABLE IF NOT EXISTS e2e_notes (id SERIAL PRIMARY KEY, title TEXT NOT NULL)")
        .await
        .expect("DDL through proxy failed");
    client
        .simple_query("INSERT INTO e2e_notes (title) VALUES ('hello lib')")
        .await
        .expect("INSERT through proxy failed");

    drop(client);
    if let Some(mut child) = cleanup.proxy_child.take() {
        let _ = child.kill();
        let _ = child.wait();
    }

    // 7. lib status
    let status_out = Command::new(bin)
        .args(["--config", &cfg_str, "status"])
        .output()
        .unwrap();
    assert!(status_out.status.success());
    let status_str = String::from_utf8_lossy(&status_out.stdout);
    assert!(status_str.contains("On branch: feat/e2e"));
    assert!(
        status_str.contains("Unstaged queries (3):"),
        "unexpected status output:\n{status_str}"
    );

    // 8. lib add all & lib commit
    let add_out = Command::new(bin)
        .args(["--config", &cfg_str, "add", "all"])
        .output()
        .unwrap();
    assert!(add_out.status.success());

    let commit_out = Command::new(bin)
        .args(["--config", &cfg_str, "commit", "-m", "E2E feature notes"])
        .output()
        .unwrap();
    assert!(commit_out.status.success());
    assert!(String::from_utf8_lossy(&commit_out.stdout).contains("E2E feature notes"));

    // 9. lib summary-doc --output
    let deploy_sql_path = temp_dir.join("e2e_deploy.sql");
    let summary_out = Command::new(bin)
        .args([
            "--config",
            &cfg_str,
            "summary-doc",
            "--output",
            deploy_sql_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(summary_out.status.success());

    let deploy_sql = std::fs::read_to_string(&deploy_sql_path).unwrap();
    assert!(deploy_sql.contains("BEGIN;"));
    assert!(deploy_sql.contains("COMMIT;"));
    assert!(!deploy_sql.contains("SELECT id, user_id, status FROM orders"));
    let pos_ddl = deploy_sql.find("CREATE TABLE IF NOT EXISTS e2e_notes").unwrap();
    let pos_ins = deploy_sql.find("INSERT INTO e2e_notes").unwrap();
    assert!(pos_ddl < pos_ins);
}

#[tokio::test]
#[ignore = "requires docker-compose.test.yml (pg-remote-qa on 5433) and Docker daemon"]
async fn dba_critical_scenarios_over_docker() {
    let bin = env!("CARGO_BIN_EXE_lib");
    let pid = std::process::id();
    let container_name = format!("lib-dba-crit-{pid}");
    let temp_dir = std::env::temp_dir().join(format!("lib_dba_crit_{pid}"));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();

    let mut cleanup = FullCycleCleanup {
        containers: vec![container_name.clone()],
        temp_dir: temp_dir.clone(),
        proxy_child: None,
    };

    let config_path = temp_dir.join("lib.toml");
    let cfg_str = config_path.to_str().unwrap().to_string();
    let local_port = 5452_u16;
    let proxy_port = 5460_u16;
    let toml_content = format!(
        r#"
[project]
name = "dba-crit"
default_branch = "main"

[remote]
connection_url = "postgres://lib_readonly:readonly_pass@127.0.0.1:5433/app_qa"
read_only_enforced = true

[local]
runtime = "docker"
postgres_image = "postgres:16-alpine"
container_name = "{container_name}"
host = "127.0.0.1"
port = {local_port}
user = "lib_local"
password = "lib_password"
database = "app_local"

[proxy]
listen_addr = "127.0.0.1:{proxy_port}"
default_select_limit = 100
enable_lazy_hydration = true
max_fk_depth = 5
"#
    );
    std::fs::write(&config_path, toml_content).unwrap();

    // Init isolated container + sync schema
    let init_out = Command::new(bin)
        .args(["--config", &cfg_str, "init"])
        .output()
        .unwrap();
    assert!(init_out.status.success());

    // Start proxy
    let proxy_child = Command::new(bin)
        .args(["--config", &cfg_str, "up"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    cleanup.proxy_child = Some(proxy_child);

    let proxy_uri = format!("postgres://lib_local:lib_password@127.0.0.1:{proxy_port}/app_local");
    let direct_uri = format!("postgres://lib_local:lib_password@127.0.0.1:{local_port}/app_local");

    let mut connected = None;
    for _ in 0..20 {
        if let Ok(pair) = tokio_postgres::connect(&proxy_uri, NoTls).await {
            connected = Some(pair);
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    let (client, conn) = connected.expect("failed to connect to proxy");
    tokio::spawn(async move {
        let _ = conn.await;
    });

    // Scenario 1: WHERE id = 220 cache-miss hydrates users + orders
    let miss_msgs = client
        .simple_query("SELECT * FROM orders WHERE id = 220")
        .await
        .unwrap();
    let miss_rows: Vec<_> = miss_msgs
        .iter()
        .filter_map(|m| match m {
            tokio_postgres::SimpleQueryMessage::Row(r) => Some(r),
            _ => None,
        })
        .collect();
    assert_eq!(miss_rows.len(), 1);
    assert_eq!(miss_rows[0].get("id"), Some("220"));

    // Scenario 2: Populate >100 orders locally, then SELECT * FROM orders (no LIMIT) -> capped at 100
    lib_cli::hydrator::hydrate_query_with_fk(
        "postgres://lib_readonly:readonly_pass@127.0.0.1:5433/app_qa",
        &direct_uri,
        true,
        "SELECT * FROM orders LIMIT 150",
        "orders",
        5,
    )
    .await
    .unwrap();

    let unbounded_msgs = client.simple_query("SELECT * FROM orders").await.unwrap();
    let unbounded_rows: Vec<_> = unbounded_msgs
        .iter()
        .filter_map(|m| match m {
            tokio_postgres::SimpleQueryMessage::Row(r) => Some(r),
            _ => None,
        })
        .collect();
    assert_eq!(
        unbounded_rows.len(),
        100,
        "unbounded SELECT * FROM orders must be limited to 100 rows"
    );

    // Scenario 3: Create stored procedure + execute DDL/DML
    client
        .simple_query(
            "CREATE TABLE IF NOT EXISTS deployment_audit (id SERIAL PRIMARY KEY, msg TEXT NOT NULL)",
        )
        .await
        .unwrap();
    client
        .simple_query(
            "CREATE OR REPLACE PROCEDURE sp_log_audit(p_msg TEXT) LANGUAGE plpgsql AS $$ BEGIN INSERT INTO deployment_audit (msg) VALUES (p_msg); END; $$",
        )
        .await
        .unwrap();
    client
        .simple_query("INSERT INTO deployment_audit (msg) VALUES ('dba-verified')")
        .await
        .unwrap();

    drop(client);
    if let Some(mut child) = cleanup.proxy_child.take() {
        let _ = child.kill();
        let _ = child.wait();
    }

    // Export summary-doc and execute it cleanly against a fresh target database
    assert!(Command::new(bin)
        .args(["--config", &cfg_str, "add", "all"])
        .output()
        .unwrap()
        .status
        .success());
    assert!(Command::new(bin)
        .args(["--config", &cfg_str, "commit", "-m", "DBA verified changes"])
        .output()
        .unwrap()
        .status
        .success());

    let deploy_path = temp_dir.join("dba_deploy.sql");
    assert!(Command::new(bin)
        .args([
            "--config",
            &cfg_str,
            "summary-doc",
            "--output",
            deploy_path.to_str().unwrap(),
        ])
        .output()
        .unwrap()
        .status
        .success());

    let deploy_sql = std::fs::read_to_string(&deploy_path).unwrap();
    assert!(deploy_sql.contains("CREATE OR REPLACE PROCEDURE sp_log_audit"));

    // Create fresh target DB in the container and execute deploy.sql cleanly
    let (admin_client, admin_conn) = tokio_postgres::connect(&direct_uri, NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = admin_conn.await;
    });
    admin_client
        .batch_execute("CREATE DATABASE qa_target;")
        .await
        .unwrap();

    let target_uri = format!("postgres://lib_local:lib_password@127.0.0.1:{local_port}/qa_target");
    let (target_client, target_conn) = tokio_postgres::connect(&target_uri, NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = target_conn.await;
    });

    target_client
        .batch_execute(&deploy_sql)
        .await
        .expect("exported summary-doc .sql must execute cleanly on a fresh database");

    let audit_count: i64 = target_client
        .query_one("SELECT COUNT(*) FROM deployment_audit WHERE msg = 'dba-verified'", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(audit_count, 1);

    let proc_exists: i64 = target_client
        .query_one(
            "SELECT COUNT(*) FROM pg_proc WHERE proname = 'sp_log_audit'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(proc_exists, 1);
}
