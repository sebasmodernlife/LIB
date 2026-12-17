pub mod sqlite;
pub mod summary_doc;

use crate::error::LibError;

pub const STATE_DB_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS project_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS branches (
    name TEXT PRIMARY KEY,
    container_name TEXT NOT NULL,
    container_id TEXT NOT NULL,
    runtime TEXT NOT NULL DEFAULT 'docker',
    local_host TEXT NOT NULL,
    local_port INTEGER NOT NULL,
    proxy_host TEXT NOT NULL,
    proxy_port INTEGER NOT NULL,
    database_name TEXT NOT NULL,
    db_user TEXT NOT NULL,
    db_password TEXT NOT NULL,
    is_active INTEGER NOT NULL DEFAULT 0 CHECK (is_active IN (0, 1)),
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE IF NOT EXISTS commits (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    branch TEXT NOT NULL,
    message TEXT NOT NULL,
    query_count INTEGER NOT NULL,
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    FOREIGN KEY (branch) REFERENCES branches(name) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS query_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    branch TEXT NOT NULL,
    query_type TEXT NOT NULL,
    raw_sql TEXT NOT NULL,
    tables_json TEXT NOT NULL DEFAULT '[]',
    status TEXT NOT NULL,
    staged INTEGER NOT NULL DEFAULT 0 CHECK (staged IN (0, 1)),
    commit_id INTEGER NULL,
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    FOREIGN KEY (branch) REFERENCES branches(name) ON DELETE CASCADE,
    FOREIGN KEY (commit_id) REFERENCES commits(id) ON DELETE SET NULL
);
"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchRecord {
    pub name: String,
    pub container_name: String,
    pub container_id: String,
    pub runtime: String,
    pub local_host: String,
    pub local_port: u16,
    pub proxy_host: String,
    pub proxy_port: u16,
    pub database: String,
    pub user: String,
    pub password: String,
    pub is_active: bool,
}

impl BranchRecord {
    pub fn proxy_uri(&self) -> String {
        format!(
            "postgres://{}:{}@{}:{}/{}",
            self.user, self.password, self.proxy_host, self.proxy_port, self.database
        )
    }

    pub fn direct_uri(&self) -> String {
        format!(
            "postgres://{}:{}@{}:{}/{}",
            self.user, self.password, self.local_host, self.local_port, self.database
        )
    }
}

#[derive(Debug, Clone)]
pub struct QueryLogEntry {
    pub branch: String,
    pub query_type: String,
    pub raw_sql: String,
    pub tables: Vec<String>,
    pub status: String,
}

#[derive(Debug, Clone)]
pub struct QueryLogRecord {
    pub id: i64,
    pub branch: String,
    pub query_type: String,
    pub raw_sql: String,
    pub tables: Vec<String>,
    pub status: String,
    pub staged: bool,
    pub commit_id: Option<i64>,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct CommitRecord {
    pub id: i64,
    pub branch: String,
    pub message: String,
    pub query_count: usize,
    pub created_at: String,
}

pub trait StateStore: Send + Sync {
    fn init_schema(&self) -> Result<(), LibError>;
    fn set_meta(&self, key: &str, value: &str) -> Result<(), LibError>;
    fn get_meta(&self, key: &str) -> Result<Option<String>, LibError>;
    fn save_branch(&self, branch: &BranchRecord) -> Result<(), LibError>;
    fn get_branch(&self, name: &str) -> Result<Option<BranchRecord>, LibError>;
    fn list_branches(&self) -> Result<Vec<BranchRecord>, LibError>;
    fn get_active_branch(&self) -> Result<Option<BranchRecord>, LibError>;
    fn set_active_branch(&self, name: &str) -> Result<(), LibError>;
    fn append_query_log(&self, entry: &QueryLogEntry) -> Result<i64, LibError>;
    fn list_query_log(&self, branch: &str) -> Result<Vec<QueryLogRecord>, LibError>;
    fn stage_queries(&self, branch: &str, ids: Option<&[i64]>) -> Result<usize, LibError>;
    fn commit_staged(&self, branch: &str, message: &str) -> Result<CommitRecord, LibError>;
    fn list_commits(&self, branch: &str) -> Result<Vec<CommitRecord>, LibError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_record_formats_proxy_and_direct_uris() {
        let rec = BranchRecord {
            name: "main".to_string(),
            container_name: "lib-test-local".to_string(),
            container_id: "abc123".to_string(),
            runtime: "docker".to_string(),
            local_host: "127.0.0.1".to_string(),
            local_port: 5434,
            proxy_host: "127.0.0.1".to_string(),
            proxy_port: 5439,
            database: "app_local".to_string(),
            user: "lib_local".to_string(),
            password: "lib_password".to_string(),
            is_active: true,
        };
        assert_eq!(
            rec.proxy_uri(),
            "postgres://lib_local:lib_password@127.0.0.1:5439/app_local"
        );
        assert_eq!(
            rec.direct_uri(),
            "postgres://lib_local:lib_password@127.0.0.1:5434/app_local"
        );
    }
}
