use std::process::Command;

use tokio_postgres::NoTls;

#[test]
fn help_displays_ascii_banner() {
    let bin = env!("CARGO_BIN_EXE_lib");
    let expected_banner = include_str!("../assets/banner.txt");

    for flag in ["--help", "-h"] {
        let output = Command::new(bin)
            .arg(flag)
            .env("NO_COLOR", "1")
            .output()
            .expect("failed to execute lib binary");

        assert!(output.status.success(), "lib {flag} exited with failure");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains(expected_banner.trim()),
            "lib {flag} output did not contain assets/banner.txt.\nOutput:\n{stdout}"
        );
    }
}

#[tokio::test]
#[ignore = "requires docker-compose.test.yml containers running"]
async fn docker_test_containers_are_reachable_and_readonly_works() {
    let remote_url = "postgres://lib_readonly:readonly_pass@127.0.0.1:5433/app_qa";
    let (remote_client, remote_conn) = tokio_postgres::connect(remote_url, NoTls)
        .await
        .expect("failed to connect to pg-remote-qa on 5433");
    tokio::spawn(async move {
        if let Err(e) = remote_conn.await {
            eprintln!("remote connection error: {e}");
        }
    });

    remote_client
        .batch_execute("SET default_transaction_read_only = on;")
        .await
        .expect("failed to enforce read-only on remote");

    let row = remote_client
        .query_one("SELECT COUNT(*) FROM orders", &[])
        .await
        .expect("failed to query orders on pg-remote-qa");
    let count: i64 = row.get(0);
    assert_eq!(count, 250, "expected 250 seeded orders in pg-remote-qa");

    // Verify read-only enforcement rejects writes
    let write_res = remote_client
        .execute(
            "INSERT INTO categories (name) VALUES ('ShouldFail')",
            &[],
        )
        .await;
    assert!(
        write_res.is_err(),
        "read-only remote connection must reject INSERT"
    );

    let local_url = "postgres://lib_local:lib_password@127.0.0.1:5434/app_local";
    let (local_client, local_conn) = tokio_postgres::connect(local_url, NoTls)
        .await
        .expect("failed to connect to pg-local-lib on 5434");
    tokio::spawn(async move {
        if let Err(e) = local_conn.await {
            eprintln!("local connection error: {e}");
        }
    });

    let ping = local_client
        .query_one("SELECT 1", &[])
        .await
        .expect("failed to ping pg-local-lib");
    let val: i32 = ping.get(0);
    assert_eq!(val, 1);
}

struct ContainerCleanup {
    container_name: String,
    temp_dir: std::path::PathBuf,
}

impl Drop for ContainerCleanup {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "-f", &self.container_name])
            .output();
        let _ = std::fs::remove_dir_all(&self.temp_dir);
    }
}

#[test]
#[ignore = "requires Docker daemon running"]
fn lib_init_provisions_isolated_container_state_db_and_prints_credentials() {
    let bin = env!("CARGO_BIN_EXE_lib");
    let pid = std::process::id();
    let container_name = format!("lib-test-init-{pid}");
    let temp_dir = std::env::temp_dir().join(format!("lib_init_e2e_{pid}"));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();

    let _cleanup = ContainerCleanup {
        container_name: container_name.clone(),
        temp_dir: temp_dir.clone(),
    };

    let config_path = temp_dir.join("lib.toml");
    let toml_content = format!(
        r#"
[project]
name = "e2e-init"
default_branch = "main"

[remote]
connection_url = "postgres://lib_readonly:readonly_pass@127.0.0.1:5433/app_qa"
read_only_enforced = true

[local]
runtime = "docker"
postgres_image = "postgres:16-alpine"
container_name = "{container_name}"
host = "127.0.0.1"
port = 5444
user = "lib_local"
password = "lib_password"
database = "app_local"

[proxy]
listen_addr = "127.0.0.1:5439"
default_select_limit = 100
enable_lazy_hydration = true
max_fk_depth = 5
"#
    );
    std::fs::write(&config_path, toml_content).unwrap();

    let output = Command::new(bin)
        .args(["--config", config_path.to_str().unwrap(), "init"])
        .output()
        .expect("failed to execute lib init");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "lib init failed.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    assert!(stdout.contains("Branch: main"));
    assert!(stdout.contains(&container_name));
    assert!(stdout.contains("postgres://lib_local:lib_password@127.0.0.1:5439/app_local"));
    assert!(stdout.contains("postgres://lib_local:lib_password@127.0.0.1:5444/app_local"));
    assert!(stdout.contains("WARNING"));

    let state_db = temp_dir.join(".lib/state.db");
    assert!(state_db.exists(), ".lib/state.db should be created");

    let store = lib_cli::store::sqlite::SqliteStore::new(&state_db);
    let active = lib_cli::store::StateStore::get_active_branch(&store)
        .unwrap()
        .expect("active branch should be saved");
    assert_eq!(active.name, "main");
    assert_eq!(active.container_name, container_name);
    assert_eq!(active.local_port, 5444);
    assert_eq!(active.proxy_port, 5439);
}

#[test]
fn lib_credentials_and_alias_creds_support_all_formats_and_branch_flag() {
    use lib_cli::store::{BranchRecord, StateStore};

    let bin = env!("CARGO_BIN_EXE_lib");
    let pid = std::process::id();
    let temp_dir = std::env::temp_dir().join(format!("lib_creds_cli_{pid}"));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();

    let config_path = temp_dir.join("lib.toml");
    std::fs::write(&config_path, "# dummy path anchor").unwrap();

    let store = lib_cli::store::sqlite::SqliteStore::new(temp_dir.join(".lib/state.db"));
    store.init_schema().unwrap();
    store
        .save_branch(&BranchRecord {
            name: "main".to_string(),
            container_name: "lib-main".to_string(),
            container_id: "aaaa1111bbbb2222".to_string(),
            runtime: "docker".to_string(),
            local_host: "127.0.0.1".to_string(),
            local_port: 5434,
            proxy_host: "127.0.0.1".to_string(),
            proxy_port: 5439,
            database: "app_local".to_string(),
            user: "lib_local".to_string(),
            password: "lib_password".to_string(),
            is_active: true,
        })
        .unwrap();
    store
        .save_branch(&BranchRecord {
            name: "feat/auth".to_string(),
            container_name: "lib-feat-auth".to_string(),
            container_id: "cccc3333dddd4444".to_string(),
            runtime: "docker".to_string(),
            local_host: "127.0.0.1".to_string(),
            local_port: 5435,
            proxy_host: "127.0.0.1".to_string(),
            proxy_port: 5440,
            database: "app_local".to_string(),
            user: "lib_local".to_string(),
            password: "lib_password".to_string(),
            is_active: false,
        })
        .unwrap();

    let uri_out = Command::new(bin)
        .args(["--config", config_path.to_str().unwrap(), "creds", "--format", "uri"])
        .output()
        .unwrap();
    assert!(uri_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&uri_out.stdout).trim(),
        "postgres://lib_local:lib_password@127.0.0.1:5439/app_local"
    );

    let json_out = Command::new(bin)
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "credentials",
            "--branch",
            "feat/auth",
            "--format",
            "json",
            "--direct",
        ])
        .output()
        .unwrap();
    assert!(json_out.status.success());
    let json_str = String::from_utf8_lossy(&json_out.stdout);
    assert!(json_str.contains("\"branch\": \"feat/auth\""));
    assert!(json_str.contains("127.0.0.1:5440"));
    assert!(json_str.contains("127.0.0.1:5435"));

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[tokio::test]
#[ignore = "requires docker-compose.test.yml containers running"]
async fn sync_schema_copies_ddl_only_from_remote_qa_to_local_lib() {
    let remote_url = "postgres://lib_readonly:readonly_pass@127.0.0.1:5433/app_qa";
    let local_url = "postgres://lib_local:lib_password@127.0.0.1:5434/app_local";

    let report = lib_cli::hydrator::sync_schema(remote_url, local_url, true)
        .await
        .expect("sync_schema should succeed");

    assert_eq!(report.tables_created, 6);
    assert!(report.views_created >= 1);
    assert!(report.functions_created >= 1);

    // Idempotent second run
    lib_cli::hydrator::sync_schema(remote_url, local_url, true)
        .await
        .expect("second sync_schema should be idempotent");

    let (local_client, local_conn) = tokio_postgres::connect(local_url, NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = local_conn.await;
    });

    // Clear any rows left by other integration tests, then re-run sync_schema
    local_client
        .batch_execute(
            "TRUNCATE TABLE order_items, orders, products, categories, users, countries RESTART IDENTITY CASCADE;",
        )
        .await
        .unwrap();
    lib_cli::hydrator::sync_schema(remote_url, local_url, true)
        .await
        .expect("sync_schema after truncate should succeed");

    // Schema-only: 0 rows in orders
    let row = local_client
        .query_one("SELECT COUNT(*) FROM orders", &[])
        .await
        .expect("orders table should exist in local");
    let count: i64 = row.get(0);
    assert_eq!(count, 0, "sync_schema must not copy data rows");

    // View and function should be callable
    let view_row = local_client
        .query_one("SELECT COUNT(*) FROM v_user_order_totals", &[])
        .await
        .expect("v_user_order_totals view should exist");
    let view_count: i64 = view_row.get(0);
    assert_eq!(view_count, 0);

    let fn_row = local_client
        .query_one("SELECT fn_get_order_count(1)", &[])
        .await
        .expect("fn_get_order_count function should exist");
    let fn_val: i32 = fn_row.get(0);
    assert_eq!(fn_val, 0);
}

#[tokio::test]
#[ignore = "requires docker-compose.test.yml containers running"]
async fn lib_preseed_hydrates_configured_tables_from_remote_qa_to_local_lib() {
    let bin = env!("CARGO_BIN_EXE_lib");
    let remote_url = "postgres://lib_readonly:readonly_pass@127.0.0.1:5433/app_qa";
    let local_url = "postgres://lib_local:lib_password@127.0.0.1:5434/app_local";

    // Ensure schema is present first
    lib_cli::hydrator::sync_schema(remote_url, local_url, true)
        .await
        .expect("sync_schema should succeed before preseed");

    let pid = std::process::id();
    let temp_dir = std::env::temp_dir().join(format!("lib_preseed_e2e_{pid}"));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();

    let config_path = temp_dir.join("lib.toml");
    let example_toml = include_str!("../lib.example.toml");
    std::fs::write(&config_path, example_toml).unwrap();

    let output = Command::new(bin)
        .args(["--config", config_path.to_str().unwrap(), "preseed"])
        .output()
        .expect("failed to execute lib preseed");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "lib preseed failed.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stdout.contains("countries"));
    assert!(stdout.contains("categories"));

    let (local_client, local_conn) = tokio_postgres::connect(local_url, NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = local_conn.await;
    });

    let countries_count: i64 = local_client
        .query_one("SELECT COUNT(*) FROM countries", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(countries_count, 5);

    let categories_count: i64 = local_client
        .query_one("SELECT COUNT(*) FROM categories", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(categories_count, 4);

    // Second run must be idempotent
    let output_2 = Command::new(bin)
        .args(["--config", config_path.to_str().unwrap(), "preseed"])
        .output()
        .unwrap();
    assert!(output_2.status.success());

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[tokio::test]
#[ignore = "requires docker-compose.test.yml containers running"]
async fn proxy_forwards_simple_and_extended_queries_to_pg_local_lib() {
    use std::sync::Arc;
    use tokio::net::TcpListener;

    // Ensure schema + preseed exist on pg-local-lib
    let remote_url = "postgres://lib_readonly:readonly_pass@127.0.0.1:5433/app_qa";
    let local_url = "postgres://lib_local:lib_password@127.0.0.1:5434/app_local";
    lib_cli::hydrator::sync_schema(remote_url, local_url, true)
        .await
        .unwrap();
    lib_cli::hydrator::preseed_tables(
        remote_url,
        local_url,
        true,
        &[lib_cli::config::PreseedTable {
            name: "countries".to_string(),
            limit: 50,
        }],
    )
    .await
    .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();

    let proxy_task = tokio::spawn(async move {
        let _ = lib_cli::proxy::serve_proxy(
            listener,
            "127.0.0.1:5434".to_string(),
            "main".to_string(),
            Arc::new(lib_cli::proxy::PassthroughInterceptor),
        )
        .await;
    });

    let proxy_url = format!(
        "postgres://lib_local:lib_password@127.0.0.1:{}/app_local",
        proxy_addr.port()
    );
    let (client, conn) = tokio_postgres::connect(&proxy_url, NoTls)
        .await
        .expect("failed to connect through LIB proxy");
    tokio::spawn(async move {
        let _ = conn.await;
    });

    // Extended Query
    let count: i64 = client
        .query_one("SELECT COUNT(*) FROM countries", &[])
        .await
        .expect("extended query through proxy failed")
        .get(0);
    assert_eq!(count, 5);

    // Simple Query ('Q')
    let msgs = client
        .simple_query("SELECT code FROM countries ORDER BY id LIMIT 1")
        .await
        .expect("simple query through proxy failed");
    assert!(msgs.iter().any(|m| matches!(m, tokio_postgres::SimpleQueryMessage::Row(_))));

    proxy_task.abort();
}

#[tokio::test]
#[ignore = "requires docker-compose.test.yml containers running"]
async fn fk_resolver_hydrates_order_220_with_parent_user_and_country_and_syncs_sequence() {
    let remote_url = "postgres://lib_readonly:readonly_pass@127.0.0.1:5433/app_qa";
    let local_url = "postgres://lib_local:lib_password@127.0.0.1:5434/app_local";

    lib_cli::hydrator::sync_schema(remote_url, local_url, true)
        .await
        .unwrap();

    let (local_client, local_conn) = tokio_postgres::connect(local_url, NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = local_conn.await;
    });

    // Clear any rows left by other integration tests, then re-run sync_schema
    local_client
        .batch_execute(
            "TRUNCATE TABLE order_items, orders, products, categories, users, countries RESTART IDENTITY CASCADE;",
        )
        .await
        .unwrap();
    lib_cli::hydrator::sync_schema(remote_url, local_url, true)
        .await
        .expect("sync_schema after truncate should succeed");

    // Reset local tables to empty
    local_client
        .batch_execute(
            "TRUNCATE TABLE order_items, orders, products, categories, users, countries RESTART IDENTITY CASCADE;",
        )
        .await
        .unwrap();

    let res = lib_cli::hydrator::hydrate_query_with_fk(
        remote_url,
        local_url,
        true,
        "SELECT * FROM orders WHERE id = 220",
        "orders",
        5,
    )
    .await
    .expect("FK hydration should succeed");

    assert_eq!(res.rows_hydrated, 3, "expected country + user + order = 3 rows");

    let order_count: i64 = local_client
        .query_one("SELECT COUNT(*) FROM orders WHERE id = 220", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(order_count, 1);

    let user_count: i64 = local_client
        .query_one("SELECT COUNT(*) FROM users", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(user_count, 1);

    let country_count: i64 = local_client
        .query_one("SELECT COUNT(*) FROM countries", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(country_count, 1);

    let seq_val: i64 = local_client
        .query_one("SELECT last_value FROM orders_id_seq", &[])
        .await
        .unwrap()
        .get(0);
    assert!(seq_val >= 220, "orders_id_seq should be synced >= 220, got {seq_val}");
}

#[tokio::test]
#[ignore = "requires docker-compose.test.yml containers running"]
async fn proxy_cache_miss_hydrates_order_220_and_parents_on_first_select() {
    use std::sync::Arc;
    use tokio::net::TcpListener;

    let remote_url = "postgres://lib_readonly:readonly_pass@127.0.0.1:5433/app_qa";
    let local_url = "postgres://lib_local:lib_password@127.0.0.1:5434/app_local";

    lib_cli::hydrator::sync_schema(remote_url, local_url, true)
        .await
        .unwrap();

    let (local_client, local_conn) = tokio_postgres::connect(local_url, NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = local_conn.await;
    });
    local_client
        .batch_execute(
            "TRUNCATE TABLE order_items, orders, products, categories, users, countries RESTART IDENTITY CASCADE;",
        )
        .await
        .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();

    let pid = std::process::id();
    let log_db_path = std::env::temp_dir().join(format!("lib_proxy_log_{pid}.db"));
    let _ = std::fs::remove_file(&log_db_path);
    let store = Arc::new(lib_cli::store::sqlite::SqliteStore::new(&log_db_path));
    lib_cli::store::StateStore::init_schema(store.as_ref()).unwrap();
    lib_cli::store::StateStore::save_branch(
        store.as_ref(),
        &lib_cli::store::BranchRecord {
            name: "main".to_string(),
            container_name: "lib-test-local".to_string(),
            container_id: "test".to_string(),
            runtime: "docker".to_string(),
            local_host: "127.0.0.1".to_string(),
            local_port: 5434,
            proxy_host: "127.0.0.1".to_string(),
            proxy_port: proxy_addr.port(),
            database: "app_local".to_string(),
            user: "lib_local".to_string(),
            password: "lib_password".to_string(),
            is_active: true,
        },
    )
    .unwrap();

    let interceptor = Arc::new(lib_cli::proxy::LazyHydrationInterceptor {
        remote_url: remote_url.to_string(),
        local_url: local_url.to_string(),
        read_only_enforced: true,
        default_select_limit: 100,
        enable_lazy_hydration: true,
        max_fk_depth: 5,
        store: Some(Arc::clone(&store) as Arc<dyn lib_cli::store::StateStore>),
    });

    let proxy_task = tokio::spawn(async move {
        let _ = lib_cli::proxy::serve_proxy(
            listener,
            "127.0.0.1:5434".to_string(),
            "main".to_string(),
            interceptor,
        )
        .await;
    });

    let proxy_url = format!(
        "postgres://lib_local:lib_password@127.0.0.1:{}/app_local",
        proxy_addr.port()
    );
    let (client, conn) = tokio_postgres::connect(&proxy_url, NoTls)
        .await
        .expect("failed to connect through proxy");
    tokio::spawn(async move {
        let _ = conn.await;
    });

    // Cache-miss on empty local DB: SELECT ... WHERE id = 220 must hydrate and return 1 row
    let msgs = client
        .simple_query("SELECT id, user_id, status FROM orders WHERE id = 220")
        .await
        .expect("simple_query through proxy failed");

    let rows: Vec<_> = msgs
        .iter()
        .filter_map(|m| match m {
            tokio_postgres::SimpleQueryMessage::Row(r) => Some(r),
            _ => None,
        })
        .collect();
    assert_eq!(rows.len(), 1, "cache-miss should return hydrated order 220");
    assert_eq!(rows[0].get("id"), Some("220"));

    // Verify parent user and country were also hydrated into pg-local-lib
    let users_cnt: i64 = local_client
        .query_one("SELECT COUNT(*) FROM users", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(users_cnt, 1);

    // Verify query_log recorded the SELECT automatically
    let logs = lib_cli::store::StateStore::list_query_log(store.as_ref(), "main").unwrap();
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].query_type, "SELECT");
    assert_eq!(logs[0].tables, vec!["orders".to_string()]);
    assert_eq!(logs[0].status, "ok");

    proxy_task.abort();
    let _ = std::fs::remove_file(&log_db_path);
}

#[test]
fn lib_status_add_and_commit_manage_query_log_workflow() {
    use lib_cli::store::{BranchRecord, QueryLogEntry, StateStore};

    let bin = env!("CARGO_BIN_EXE_lib");
    let pid = std::process::id();
    let temp_dir = std::env::temp_dir().join(format!("lib_git_flow_{pid}"));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();

    let config_path = temp_dir.join("lib.toml");
    std::fs::write(&config_path, "# anchor").unwrap();

    let store = lib_cli::store::sqlite::SqliteStore::new(temp_dir.join(".lib/state.db"));
    store.init_schema().unwrap();
    store
        .save_branch(&BranchRecord {
            name: "main".to_string(),
            container_name: "lib-main".to_string(),
            container_id: "111122223333".to_string(),
            runtime: "docker".to_string(),
            local_host: "127.0.0.1".to_string(),
            local_port: 5434,
            proxy_host: "127.0.0.1".to_string(),
            proxy_port: 5439,
            database: "app_local".to_string(),
            user: "lib_local".to_string(),
            password: "lib_password".to_string(),
            is_active: true,
        })
        .unwrap();
    store
        .append_query_log(&QueryLogEntry {
            branch: "main".to_string(),
            query_type: "DDL".to_string(),
            raw_sql: "CREATE TABLE notes (id SERIAL PRIMARY KEY, body TEXT)".to_string(),
            tables: vec!["notes".to_string()],
            status: "ok".to_string(),
        })
        .unwrap();

    let status_out = Command::new(bin)
        .args(["--config", config_path.to_str().unwrap(), "status"])
        .output()
        .unwrap();
    assert!(status_out.status.success());
    let status_str = String::from_utf8_lossy(&status_out.stdout);
    assert!(status_str.contains("Unstaged queries (1):"));

    let add_out = Command::new(bin)
        .args(["--config", config_path.to_str().unwrap(), "add", "all"])
        .output()
        .unwrap();
    assert!(add_out.status.success());
    assert!(String::from_utf8_lossy(&add_out.stdout).contains("Staged 1 query(ies)"));

    let commit_out = Command::new(bin)
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "commit",
            "-m",
            "Create notes table",
        ])
        .output()
        .unwrap();
    assert!(commit_out.status.success());
    assert!(String::from_utf8_lossy(&commit_out.stdout).contains("Create notes table"));

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
#[ignore = "requires Docker daemon running"]
fn lib_branch_creates_isolated_container_and_prints_credentials() {
    let bin = env!("CARGO_BIN_EXE_lib");
    let pid = std::process::id();
    let base_container = format!("lib-test-br-{pid}");
    let feat_container = format!("{base_container}-feat-orders");
    let temp_dir = std::env::temp_dir().join(format!("lib_branch_e2e_{pid}"));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();

    struct MultiContainerCleanup(Vec<String>, std::path::PathBuf);
    impl Drop for MultiContainerCleanup {
        fn drop(&mut self) {
            for c in &self.0 {
                let _ = Command::new("docker").args(["rm", "-f", c]).output();
            }
            let _ = std::fs::remove_dir_all(&self.1);
        }
    }
    let _cleanup = MultiContainerCleanup(
        vec![base_container.clone(), feat_container.clone()],
        temp_dir.clone(),
    );

    let config_path = temp_dir.join("lib.toml");
    let toml_content = format!(
        r#"
[project]
name = "e2e-branch"
default_branch = "main"

[remote]
connection_url = "postgres://lib_readonly:readonly_pass@127.0.0.1:5433/app_qa"
read_only_enforced = true

[local]
runtime = "docker"
postgres_image = "postgres:16-alpine"
container_name = "{base_container}"
host = "127.0.0.1"
port = 5446
user = "lib_local"
password = "lib_password"
database = "app_local"

[proxy]
listen_addr = "127.0.0.1:5439"
"#
    );
    std::fs::write(&config_path, toml_content).unwrap();

    let init_out = Command::new(bin)
        .args(["--config", config_path.to_str().unwrap(), "init"])
        .output()
        .unwrap();
    assert!(init_out.status.success());

    let branch_out = Command::new(bin)
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "branch",
            "feat/orders",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&branch_out.stdout);
    let stderr = String::from_utf8_lossy(&branch_out.stderr);
    assert!(
        branch_out.status.success(),
        "lib branch failed.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stdout.contains("Branch: feat/orders"));
    assert!(stdout.contains(&feat_container));
    assert!(stdout.contains("postgres://lib_local:lib_password@127.0.0.1:5439/app_local"));
    assert!(stdout.contains("postgres://lib_local:lib_password@127.0.0.1:5447/app_local"));
}

#[test]
fn lib_summary_doc_filters_orders_selects_interactively_and_exports_sql() {
    use std::io::Write;
    use std::process::Stdio;
    use lib_cli::store::{BranchRecord, QueryLogEntry, StateStore};

    let bin = env!("CARGO_BIN_EXE_lib");
    let pid = std::process::id();
    let temp_dir = std::env::temp_dir().join(format!("lib_summary_doc_{pid}"));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();

    let config_path = temp_dir.join("lib.toml");
    std::fs::write(&config_path, "# anchor").unwrap();

    let store = lib_cli::store::sqlite::SqliteStore::new(temp_dir.join(".lib/state.db"));
    store.init_schema().unwrap();
    store
        .save_branch(&BranchRecord {
            name: "main".to_string(),
            container_name: "lib-main".to_string(),
            container_id: "111122223333".to_string(),
            runtime: "docker".to_string(),
            local_host: "127.0.0.1".to_string(),
            local_port: 5434,
            proxy_host: "127.0.0.1".to_string(),
            proxy_port: 5439,
            database: "app_local".to_string(),
            user: "lib_local".to_string(),
            password: "lib_password".to_string(),
            is_active: true,
        })
        .unwrap();

    let id_sel = store
        .append_query_log(&QueryLogEntry {
            branch: "main".to_string(),
            query_type: "SELECT".to_string(),
            raw_sql: "SELECT * FROM orders LIMIT 100".to_string(),
            tables: vec!["orders".to_string()],
            status: "ok".to_string(),
        })
        .unwrap();
    let id_ins = store
        .append_query_log(&QueryLogEntry {
            branch: "main".to_string(),
            query_type: "INSERT".to_string(),
            raw_sql: "INSERT INTO categories (name) VALUES ('Gaming')".to_string(),
            tables: vec!["categories".to_string()],
            status: "ok".to_string(),
        })
        .unwrap();
    let _id_ddl = store
        .append_query_log(&QueryLogEntry {
            branch: "main".to_string(),
            query_type: "DDL".to_string(),
            raw_sql: "CREATE TABLE audit_log (id SERIAL PRIMARY KEY, note TEXT)".to_string(),
            tables: vec!["audit_log".to_string()],
            status: "ok".to_string(),
        })
        .unwrap();
    let _ = id_sel;

    let export_path = temp_dir.join("deploy.sql");
    let out = Command::new(bin)
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "summary-doc",
            "--output",
            export_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(out.status.success());

    let sql = std::fs::read_to_string(&export_path).unwrap();
    assert!(sql.contains("BEGIN;"));
    assert!(sql.contains("COMMIT;"));
    assert!(!sql.contains("SELECT * FROM orders"));
    let pos_ddl = sql.find("CREATE TABLE audit_log").unwrap();
    let pos_ins = sql.find("INSERT INTO categories").unwrap();
    assert!(pos_ddl < pos_ins, "DDL must precede DML in exported script");

    // Test interactive selection picking only the INSERT ID
    let mut child = Command::new(bin)
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "summary-doc",
            "--interactive",
            "--no-tx",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "{id_ins}").unwrap();
    }
    let interactive_out = child.wait_with_output().unwrap();
    assert!(interactive_out.status.success());
    let interactive_stdout = String::from_utf8_lossy(&interactive_out.stdout);
    assert!(interactive_stdout.contains("INSERT INTO categories"));
    assert!(!interactive_stdout.contains("BEGIN;"));

    let _ = std::fs::remove_dir_all(&temp_dir);
}
