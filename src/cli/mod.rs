pub mod output;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use clap::{Parser, Subcommand};

use crate::cli::output::{format_credentials, format_credentials_block, CredentialsFormat};
use crate::config::LibConfig;
use crate::error::LibError;
use crate::runtime::{create_runtime, ContainerSpec};
use crate::store::sqlite::SqliteStore;
use crate::store::{BranchRecord, StateStore};

pub const BANNER: &str = include_str!("../../assets/banner.txt");

#[derive(Debug, Parser)]
#[command(
    name = "lib",
    version,
    about = "LIB (Let It Be) - Isolated Local PostgreSQL & Lazy Hydration CLI",
    before_help = BANNER
)]
pub struct Cli {
    /// Path to configuration file
    #[arg(short, long, global = true, default_value = "lib.toml")]
    pub config: PathBuf,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Initialize isolated local PostgreSQL environment and .lib/state.db
    Init,

    /// Create or switch local branches
    Branch {
        /// Branch name to create or switch to
        name: Option<String>,
    },

    /// Show connection credentials for the active or specified branch
    #[command(alias = "creds")]
    Credentials {
        /// Target branch name (defaults to active branch)
        #[arg(long)]
        branch: Option<String>,

        /// Output format
        #[arg(long, value_enum, default_value_t = CredentialsFormat::Table)]
        format: CredentialsFormat,

        /// Include direct Docker container URI (bypasses proxy and summary-doc)
        #[arg(long)]
        direct: bool,
    },

    /// Pre-seed configured tables from remote read-only database
    Preseed,

    /// Start the local LIB PostgreSQL proxy
    #[command(alias = "proxy")]
    Up,

    /// Show local branch and staged query status
    Status,

    /// Stage queries from query_log for commit
    Add {
        /// Query IDs or 'all'
        targets: Vec<String>,
    },

    /// Commit staged queries to local branch history
    Commit {
        /// Commit message
        #[arg(short, long)]
        message: String,
    },

    /// Export clean, ordered SQL deployment script from local history
    SummaryDoc {
        /// Target branch name (defaults to active branch)
        #[arg(long)]
        branch: Option<String>,

        /// Filter by query type (ddl, insert, update, delete, select)
        #[arg(long, value_delimiter = ',')]
        r#type: Vec<String>,

        /// Output .sql file path
        #[arg(short, long)]
        output: Option<PathBuf>,

        /// Interactively select which statements to include from terminal
        #[arg(short, long)]
        interactive: bool,

        /// Omit BEGIN; ... COMMIT; transactional wrapper
        #[arg(long)]
        no_tx: bool,

        /// Include only committed queries
        #[arg(long)]
        only_committed: bool,
    },
}

pub fn state_db_path_for_config(config_path: &Path) -> PathBuf {
    match config_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(".lib/state.db"),
        _ => PathBuf::from(".lib/state.db"),
    }
}

pub async fn dispatch(cli: Cli) -> Result<(), LibError> {
    match cli.command {
        Commands::Init => handle_init(&cli.config).await,
        Commands::Branch { name } => handle_branch(&cli.config, name).await,
        Commands::Credentials {
            branch,
            format,
            direct,
        } => handle_credentials(&cli.config, branch, format, direct),
        Commands::Preseed => handle_preseed(&cli.config).await,
        Commands::Up => handle_up(&cli.config).await,
        Commands::Status => handle_status(&cli.config).await,
        Commands::Add { targets } => handle_add(&cli.config, targets),
        Commands::Commit { message } => handle_commit(&cli.config, message),
        Commands::SummaryDoc {
            branch,
            r#type,
            output,
            interactive,
            no_tx,
            only_committed,
        } => handle_summary_doc(
            &cli.config,
            branch,
            r#type,
            output,
            interactive,
            !no_tx,
            only_committed,
        ),
    }
}

async fn handle_init(config_path: &Path) -> Result<(), LibError> {
    let cfg = LibConfig::from_file(config_path)?;
    let runtime = create_runtime(&cfg.local.runtime)?;
    runtime.is_available().await?;

    let container_name = cfg.resolved_container_name();
    let spec = ContainerSpec {
        name: container_name.clone(),
        image: cfg.local.postgres_image.clone(),
        host: cfg.local.host.clone(),
        host_port: cfg.local.port,
        user: cfg.local.user.clone(),
        password: cfg.local.password.clone(),
        database: cfg.local.database.clone(),
    };

    let info = runtime.ensure_postgres(&spec).await?;

    let proxy_addr: SocketAddr = cfg.proxy.listen_addr.parse().map_err(|e| {
        LibError::Config(format!("Invalid proxy.listen_addr '{}': {e}", cfg.proxy.listen_addr))
    })?;

    let store = SqliteStore::new(state_db_path_for_config(config_path));
    store.init_schema()?;
    store.set_meta("schema_version", "1")?;
    store.set_meta("project_name", &cfg.project.name)?;

    let branch = BranchRecord {
        name: cfg.project.default_branch.clone(),
        container_name: info.name,
        container_id: info.id,
        runtime: cfg.local.runtime.clone(),
        local_host: cfg.local.host.clone(),
        local_port: info.port,
        proxy_host: proxy_addr.ip().to_string(),
        proxy_port: proxy_addr.port(),
        database: cfg.local.database.clone(),
        user: cfg.local.user.clone(),
        password: cfg.local.password.clone(),
        is_active: true,
    };

    store.save_branch(&branch)?;

    let report = crate::hydrator::sync_schema(
        &cfg.remote.connection_url,
        &branch.direct_uri(),
        cfg.remote.read_only_enforced,
    )
    .await?;
    tracing::info!(
        "Schema synced: {} tables, {} constraints, {} views, {} functions",
        report.tables_created,
        report.constraints_applied,
        report.views_created,
        report.functions_created
    );

    println!("{}", format_credentials_block(&branch, true));
    Ok(())
}

fn handle_credentials(
    config_path: &Path,
    branch_name: Option<String>,
    format: CredentialsFormat,
    direct: bool,
) -> Result<(), LibError> {
    let db_path = state_db_path_for_config(config_path);
    if !db_path.exists() {
        return Err(LibError::Store(format!(
            "State database '{}' not found. Run 'lib init' first.",
            db_path.display()
        )));
    }

    let store = SqliteStore::new(db_path);
    let record = match branch_name {
        Some(name) => store
            .get_branch(&name)?
            .ok_or_else(|| LibError::Store(format!("Branch '{name}' not found")))?,
        None => store
            .get_active_branch()?
            .ok_or_else(|| LibError::Store("No active branch found. Run 'lib init' first.".to_string()))?,
    };

    let rendered = format_credentials(&record, format, direct)?;
    println!("{rendered}");
    Ok(())
}

async fn handle_preseed(config_path: &Path) -> Result<(), LibError> {
    let cfg = LibConfig::from_file(config_path)?;
    let db_path = state_db_path_for_config(config_path);

    let local_uri = if db_path.exists() {
        let store = SqliteStore::new(db_path);
        match store.get_active_branch()? {
            Some(branch) => branch.direct_uri(),
            None => format!(
                "postgres://{}:{}@{}:{}/{}",
                cfg.local.user, cfg.local.password, cfg.local.host, cfg.local.port, cfg.local.database
            ),
        }
    } else {
        format!(
            "postgres://{}:{}@{}:{}/{}",
            cfg.local.user, cfg.local.password, cfg.local.host, cfg.local.port, cfg.local.database
        )
    };

    let report = crate::hydrator::preseed_tables(
        &cfg.remote.connection_url,
        &local_uri,
        cfg.remote.read_only_enforced,
        &cfg.preseed.tables,
    )
    .await?;

    println!(
        "Pre-seed completed: {} table(s), {} row(s) inserted.",
        report.tables_seeded, report.total_rows_inserted
    );
    for (table, count) in report.details {
        println!("  - {table}: {count} row(s) inserted");
    }
    Ok(())
}

async fn handle_up(config_path: &Path) -> Result<(), LibError> {
    let cfg = LibConfig::from_file(config_path)?;
    let db_path = state_db_path_for_config(config_path);

    let (branch_name, listen_addr, upstream_addr, local_url, store_opt) = if db_path.exists() {
        let store = std::sync::Arc::new(SqliteStore::new(&db_path));
        match store.get_active_branch()? {
            Some(branch) => (
                branch.name.clone(),
                format!("{}:{}", branch.proxy_host, branch.proxy_port),
                format!("{}:{}", branch.local_host, branch.local_port),
                branch.direct_uri(),
                Some(store as std::sync::Arc<dyn StateStore>),
            ),
            None => (
                cfg.project.default_branch.clone(),
                cfg.proxy.listen_addr.clone(),
                format!("{}:{}", cfg.local.host, cfg.local.port),
                format!(
                    "postgres://{}:{}@{}:{}/{}",
                    cfg.local.user, cfg.local.password, cfg.local.host, cfg.local.port, cfg.local.database
                ),
                Some(store as std::sync::Arc<dyn StateStore>),
            ),
        }
    } else {
        (
            cfg.project.default_branch.clone(),
            cfg.proxy.listen_addr.clone(),
            format!("{}:{}", cfg.local.host, cfg.local.port),
            format!(
                "postgres://{}:{}@{}:{}/{}",
                cfg.local.user, cfg.local.password, cfg.local.host, cfg.local.port, cfg.local.database
            ),
            None,
        )
    };

    println!("LIB Proxy listening on {listen_addr} -> {upstream_addr} (branch: {branch_name})");
    let interceptor = std::sync::Arc::new(crate::proxy::LazyHydrationInterceptor {
        remote_url: cfg.remote.connection_url.clone(),
        local_url,
        read_only_enforced: cfg.remote.read_only_enforced,
        default_select_limit: cfg.proxy.default_select_limit,
        enable_lazy_hydration: cfg.proxy.enable_lazy_hydration,
        max_fk_depth: cfg.proxy.max_fk_depth,
        store: store_opt,
    });
    tokio::select! {
        res = crate::proxy::start_proxy(&listen_addr, &upstream_addr, branch_name, interceptor) => res,
        _ = tokio::signal::ctrl_c() => {
            println!("\nLIB Proxy stopped.");
            Ok(())
        }
    }
}

fn require_store(config_path: &Path) -> Result<SqliteStore, LibError> {
    let db_path = state_db_path_for_config(config_path);
    if !db_path.exists() {
        return Err(LibError::Store(format!(
            "State database '{}' not found. Run 'lib init' first.",
            db_path.display()
        )));
    }
    Ok(SqliteStore::new(db_path))
}

fn sanitize_branch_slug(name: &str) -> String {
    name.trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_string()
}

async fn handle_branch(config_path: &Path, name: Option<String>) -> Result<(), LibError> {
    let store = require_store(config_path)?;
    let Some(branch_name) = name else {
        let branches = store.list_branches()?;
        if branches.is_empty() {
            println!("No branches found.");
            return Ok(());
        }
        for b in branches {
            let marker = if b.is_active { "*" } else { " " };
            println!(
                "{marker} {:<20} container={} ({}:{})",
                b.name, b.container_name, b.local_host, b.local_port
            );
        }
        return Ok(());
    };

    let cfg = LibConfig::from_file(config_path)?;
    let runtime = create_runtime(&cfg.local.runtime)?;
    runtime.is_available().await?;

    if let Some(existing) = store.get_branch(&branch_name)? {
        let spec = ContainerSpec {
            name: existing.container_name.clone(),
            image: cfg.local.postgres_image.clone(),
            host: existing.local_host.clone(),
            host_port: existing.local_port,
            user: existing.user.clone(),
            password: existing.password.clone(),
            database: existing.database.clone(),
        };
        let _ = runtime.ensure_postgres(&spec).await?;
        store.set_active_branch(&branch_name)?;
        let updated = store.get_branch(&branch_name)?.unwrap_or(existing);
        println!("{}", format_credentials_block(&updated, true));
        return Ok(());
    }

    let existing_branches = store.list_branches()?;
    let max_port = existing_branches
        .iter()
        .map(|b| b.local_port)
        .max()
        .unwrap_or(cfg.local.port);
    let proxy_addr: SocketAddr = cfg.proxy.listen_addr.parse().map_err(|e| {
        LibError::Config(format!("Invalid proxy.listen_addr '{}': {e}", cfg.proxy.listen_addr))
    })?;
    let mut next_port = max_port.saturating_add(1);
    if next_port == proxy_addr.port() {
        next_port = next_port.saturating_add(1);
    }

    let slug = sanitize_branch_slug(&branch_name);
    let container_name = format!("{}-{slug}", cfg.resolved_container_name());
    let spec = ContainerSpec {
        name: container_name.clone(),
        image: cfg.local.postgres_image.clone(),
        host: cfg.local.host.clone(),
        host_port: next_port,
        user: cfg.local.user.clone(),
        password: cfg.local.password.clone(),
        database: cfg.local.database.clone(),
    };

    let info = runtime.ensure_postgres(&spec).await?;
    let branch = BranchRecord {
        name: branch_name,
        container_name: info.name,
        container_id: info.id,
        runtime: cfg.local.runtime.clone(),
        local_host: cfg.local.host.clone(),
        local_port: info.port,
        proxy_host: proxy_addr.ip().to_string(),
        proxy_port: proxy_addr.port(),
        database: cfg.local.database.clone(),
        user: cfg.local.user.clone(),
        password: cfg.local.password.clone(),
        is_active: true,
    };

    crate::hydrator::sync_schema(
        &cfg.remote.connection_url,
        &branch.direct_uri(),
        cfg.remote.read_only_enforced,
    )
    .await?;

    if !cfg.preseed.tables.is_empty() {
        crate::hydrator::preseed_tables(
            &cfg.remote.connection_url,
            &branch.direct_uri(),
            cfg.remote.read_only_enforced,
            &cfg.preseed.tables,
        )
        .await?;
    }

    store.save_branch(&branch)?;
    println!("{}", format_credentials_block(&branch, true));
    Ok(())
}

async fn handle_status(config_path: &Path) -> Result<(), LibError> {
    let store = require_store(config_path)?;
    let branch = store
        .get_active_branch()?
        .ok_or_else(|| LibError::Store("No active branch found. Run 'lib init' first.".to_string()))?;

    let logs = store.list_query_log(&branch.name)?;
    let commits = store.list_commits(&branch.name)?;
    let staged: Vec<_> = logs
        .iter()
        .filter(|q| q.staged && q.commit_id.is_none())
        .collect();
    let unstaged: Vec<_> = logs
        .iter()
        .filter(|q| !q.staged && q.commit_id.is_none())
        .collect();

    println!("On branch: {}", branch.name);
    println!(
        "Container: {} ({}:{})",
        branch.container_name, branch.local_host, branch.local_port
    );
    println!("Commits  : {}", commits.len());
    println!("\nStaged queries ({}):", staged.len());
    for q in &staged {
        println!("  [#{:>3}] {:<6} {}", q.id, q.query_type, q.raw_sql.trim());
    }
    println!("\nUnstaged queries ({}):", unstaged.len());
    for q in &unstaged {
        println!("  [#{:>3}] {:<6} {}", q.id, q.query_type, q.raw_sql.trim());
    }
    Ok(())
}

fn handle_add(config_path: &Path, targets: Vec<String>) -> Result<(), LibError> {
    let store = require_store(config_path)?;
    let branch = store
        .get_active_branch()?
        .ok_or_else(|| LibError::Store("No active branch found. Run 'lib init' first.".to_string()))?;

    let count = if targets.is_empty()
        || (targets.len() == 1 && (targets[0] == "all" || targets[0] == "."))
    {
        store.stage_queries(&branch.name, None)?
    } else {
        let mut ids = Vec::with_capacity(targets.len());
        for t in targets {
            let id = t.parse::<i64>().map_err(|_| {
                LibError::Config(format!("Invalid query ID '{t}'. Use numeric IDs or 'all'."))
            })?;
            ids.push(id);
        }
        store.stage_queries(&branch.name, Some(&ids))?
    };

    println!("Staged {count} query(ies) on branch '{}'.", branch.name);
    Ok(())
}

fn handle_commit(config_path: &Path, message: String) -> Result<(), LibError> {
    let store = require_store(config_path)?;
    let branch = store
        .get_active_branch()?
        .ok_or_else(|| LibError::Store("No active branch found. Run 'lib init' first.".to_string()))?;

    let commit = store.commit_staged(&branch.name, &message)?;
    println!(
        "[{} #{}] {} ({} query(ies))",
        commit.branch, commit.id, commit.message, commit.query_count
    );
    Ok(())
}

fn handle_summary_doc(
    config_path: &Path,
    branch_name: Option<String>,
    types: Vec<String>,
    output: Option<PathBuf>,
    interactive: bool,
    transactional: bool,
    only_committed: bool,
) -> Result<(), LibError> {
    use std::io::{self, BufRead, Write};

    use crate::store::summary_doc::{filter_and_order_queries, render_summary_sql, SummaryDocOptions};

    let store = require_store(config_path)?;
    let branch = match branch_name {
        Some(name) => store
            .get_branch(&name)?
            .ok_or_else(|| LibError::Store(format!("Branch '{name}' not found")))?,
        None => store
            .get_active_branch()?
            .ok_or_else(|| LibError::Store("No active branch found. Run 'lib init' first.".to_string()))?,
    };

    let logs = store.list_query_log(&branch.name)?;
    let mut opts = SummaryDocOptions {
        branch: branch.name.clone(),
        types,
        selected_ids: None,
        only_committed,
        transactional,
    };

    let candidates = filter_and_order_queries(&logs, &opts);
    if interactive && !candidates.is_empty() {
        println!("Available statements on branch '{}':", branch.name);
        for q in &candidates {
            println!("  [#{:>3}] {:<6} {}", q.id, q.query_type, q.raw_sql.trim());
        }
        print!("Select IDs (comma-separated, or 'all') [all]: ");
        io::stdout().flush()?;

        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        let trimmed = line.trim();
        if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("all") {
            let mut ids = Vec::new();
            for part in trimmed.split(',') {
                let p = part.trim();
                if p.is_empty() {
                    continue;
                }
                let id = p.parse::<i64>().map_err(|_| {
                    LibError::Config(format!("Invalid query ID '{p}' in interactive selection"))
                })?;
                ids.push(id);
            }
            opts.selected_ids = Some(ids);
        }
    }

    let final_count = filter_and_order_queries(&logs, &opts).len();
    let rendered = render_summary_sql(&logs, &opts);

    if let Some(out_path) = output {
        if let Some(parent) = out_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        std::fs::write(&out_path, &rendered)?;
        println!(
            "Exported {} statement(s) to '{}'.",
            final_count,
            out_path.display()
        );
    } else {
        print!("{rendered}");
    }

    Ok(())
}
