use std::path::PathBuf;

use rusqlite::{params, Connection, OptionalExtension};

use crate::error::LibError;
use crate::store::{BranchRecord, CommitRecord, QueryLogEntry, QueryLogRecord, StateStore, STATE_DB_SCHEMA_SQL};

#[derive(Debug, Clone)]
pub struct SqliteStore {
    pub db_path: PathBuf,
}

impl SqliteStore {
    pub fn new(db_path: impl Into<PathBuf>) -> Self {
        Self {
            db_path: db_path.into(),
        }
    }

    fn open(&self) -> Result<Connection, LibError> {
        if let Some(parent) = self.db_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(&self.db_path)
            .map_err(|e| LibError::Store(format!("Failed to open '{}': {e}", self.db_path.display())))?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")
            .map_err(|e| LibError::Store(format!("Failed to enable foreign_keys pragma: {e}")))?;
        Ok(conn)
    }

    fn row_to_branch(row: &rusqlite::Row<'_>) -> rusqlite::Result<BranchRecord> {
        let port_local: i64 = row.get(5)?;
        let port_proxy: i64 = row.get(7)?;
        let is_active_int: i64 = row.get(11)?;
        Ok(BranchRecord {
            name: row.get(0)?,
            container_name: row.get(1)?,
            container_id: row.get(2)?,
            runtime: row.get(3)?,
            local_host: row.get(4)?,
            local_port: port_local as u16,
            proxy_host: row.get(6)?,
            proxy_port: port_proxy as u16,
            database: row.get(8)?,
            user: row.get(9)?,
            password: row.get(10)?,
            is_active: is_active_int == 1,
        })
    }
}

impl StateStore for SqliteStore {
    fn init_schema(&self) -> Result<(), LibError> {
        let conn = self.open()?;
        conn.execute_batch(STATE_DB_SCHEMA_SQL)
            .map_err(|e| LibError::Store(format!("Failed to initialize state.db schema: {e}")))?;
        Ok(())
    }

    fn set_meta(&self, key: &str, value: &str) -> Result<(), LibError> {
        let conn = self.open()?;
        conn.execute(
            "INSERT INTO project_meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )
        .map_err(|e| LibError::Store(format!("Failed to set meta '{key}': {e}")))?;
        Ok(())
    }

    fn get_meta(&self, key: &str) -> Result<Option<String>, LibError> {
        let conn = self.open()?;
        conn.query_row(
            "SELECT value FROM project_meta WHERE key = ?1",
            params![key],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| LibError::Store(format!("Failed to get meta '{key}': {e}")))
    }

    fn save_branch(&self, branch: &BranchRecord) -> Result<(), LibError> {
        let mut conn = self.open()?;
        let tx = conn
            .transaction()
            .map_err(|e| LibError::Store(format!("Failed to start transaction: {e}")))?;

        if branch.is_active {
            tx.execute("UPDATE branches SET is_active = 0", [])
                .map_err(|e| LibError::Store(format!("Failed to clear active branch: {e}")))?;
        }

        tx.execute(
            "INSERT INTO branches (
                name, container_name, container_id, runtime,
                local_host, local_port, proxy_host, proxy_port,
                database_name, db_user, db_password, is_active, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, datetime('now'))
            ON CONFLICT(name) DO UPDATE SET
                container_name = excluded.container_name,
                container_id = excluded.container_id,
                runtime = excluded.runtime,
                local_host = excluded.local_host,
                local_port = excluded.local_port,
                proxy_host = excluded.proxy_host,
                proxy_port = excluded.proxy_port,
                database_name = excluded.database_name,
                db_user = excluded.db_user,
                db_password = excluded.db_password,
                is_active = excluded.is_active,
                updated_at = datetime('now')",
            params![
                branch.name,
                branch.container_name,
                branch.container_id,
                branch.runtime,
                branch.local_host,
                i64::from(branch.local_port),
                branch.proxy_host,
                i64::from(branch.proxy_port),
                branch.database,
                branch.user,
                branch.password,
                if branch.is_active { 1_i64 } else { 0_i64 },
            ],
        )
        .map_err(|e| LibError::Store(format!("Failed to save branch '{}': {e}", branch.name)))?;

        tx.commit()
            .map_err(|e| LibError::Store(format!("Failed to commit save_branch: {e}")))?;
        Ok(())
    }

    fn get_branch(&self, name: &str) -> Result<Option<BranchRecord>, LibError> {
        let conn = self.open()?;
        conn.query_row(
            "SELECT name, container_name, container_id, runtime,
                    local_host, local_port, proxy_host, proxy_port,
                    database_name, db_user, db_password, is_active
             FROM branches WHERE name = ?1",
            params![name],
            Self::row_to_branch,
        )
        .optional()
        .map_err(|e| LibError::Store(format!("Failed to get branch '{name}': {e}")))
    }

    fn list_branches(&self) -> Result<Vec<BranchRecord>, LibError> {
        let conn = self.open()?;
        let mut stmt = conn
            .prepare(
                "SELECT name, container_name, container_id, runtime,
                        local_host, local_port, proxy_host, proxy_port,
                        database_name, db_user, db_password, is_active
                 FROM branches ORDER BY is_active DESC, name ASC",
            )
            .map_err(|e| LibError::Store(format!("Failed to prepare list_branches: {e}")))?;
        let rows = stmt
            .query_map([], Self::row_to_branch)
            .map_err(|e| LibError::Store(format!("Failed to query branches: {e}")))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| LibError::Store(format!("Failed to decode branch row: {e}")))?);
        }
        Ok(out)
    }

    fn get_active_branch(&self) -> Result<Option<BranchRecord>, LibError> {
        let conn = self.open()?;
        conn.query_row(
            "SELECT name, container_name, container_id, runtime,
                    local_host, local_port, proxy_host, proxy_port,
                    database_name, db_user, db_password, is_active
             FROM branches WHERE is_active = 1 LIMIT 1",
            [],
            Self::row_to_branch,
        )
        .optional()
        .map_err(|e| LibError::Store(format!("Failed to get active branch: {e}")))
    }

    fn set_active_branch(&self, name: &str) -> Result<(), LibError> {
        let mut conn = self.open()?;
        let tx = conn
            .transaction()
            .map_err(|e| LibError::Store(format!("Failed to start transaction: {e}")))?;
        let exists: Option<String> = tx
            .query_row(
                "SELECT name FROM branches WHERE name = ?1",
                params![name],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| LibError::Store(format!("Failed to check branch '{name}': {e}")))?;
        if exists.is_none() {
            return Err(LibError::Store(format!("Branch '{name}' does not exist")));
        }

        tx.execute("UPDATE branches SET is_active = 0", [])
            .map_err(|e| LibError::Store(format!("Failed to clear active branch: {e}")))?;
        tx.execute(
            "UPDATE branches SET is_active = 1, updated_at = datetime('now') WHERE name = ?1",
            params![name],
        )
        .map_err(|e| LibError::Store(format!("Failed to activate branch '{name}': {e}")))?;
        tx.commit()
            .map_err(|e| LibError::Store(format!("Failed to commit set_active_branch: {e}")))?;
        Ok(())
    }

    fn append_query_log(&self, entry: &QueryLogEntry) -> Result<i64, LibError> {
        let conn = self.open()?;
        let tables_json = serde_json::to_string(&entry.tables)
            .map_err(|e| LibError::Store(format!("Failed to serialize tables: {e}")))?;
        conn.execute(
            "INSERT INTO query_log (branch, query_type, raw_sql, tables_json, status)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                entry.branch,
                entry.query_type,
                entry.raw_sql,
                tables_json,
                entry.status
            ],
        )
        .map_err(|e| LibError::Store(format!("Failed to append query_log: {e}")))?;
        Ok(conn.last_insert_rowid())
    }

    fn list_query_log(&self, branch: &str) -> Result<Vec<QueryLogRecord>, LibError> {
        let conn = self.open()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, branch, query_type, raw_sql, tables_json, status, staged, commit_id, created_at
                 FROM query_log WHERE branch = ?1 ORDER BY id ASC",
            )
            .map_err(|e| LibError::Store(format!("Failed to prepare list_query_log: {e}")))?;
        let rows = stmt
            .query_map(params![branch], |row| {
                let tables_str: String = row.get(4)?;
                let tables: Vec<String> = serde_json::from_str(&tables_str).unwrap_or_default();
                let staged_int: i64 = row.get(6)?;
                Ok(QueryLogRecord {
                    id: row.get(0)?,
                    branch: row.get(1)?,
                    query_type: row.get(2)?,
                    raw_sql: row.get(3)?,
                    tables,
                    status: row.get(5)?,
                    staged: staged_int == 1,
                    commit_id: row.get(7)?,
                    created_at: row.get(8)?,
                })
            })
            .map_err(|e| LibError::Store(format!("Failed to query query_log: {e}")))?;

        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| LibError::Store(format!("Failed to decode query_log row: {e}")))?);
        }
        Ok(out)
    }

    fn stage_queries(&self, branch: &str, ids: Option<&[i64]>) -> Result<usize, LibError> {
        let mut conn = self.open()?;
        let tx = conn
            .transaction()
            .map_err(|e| LibError::Store(format!("Failed to start transaction: {e}")))?;

        let updated = match ids {
            None => tx
                .execute(
                    "UPDATE query_log SET staged = 1 WHERE branch = ?1 AND commit_id IS NULL AND staged = 0",
                    params![branch],
                )
                .map_err(|e| LibError::Store(format!("Failed to stage all queries: {e}")))?,
            Some(id_list) => {
                let mut count = 0usize;
                for id in id_list {
                    count += tx
                        .execute(
                            "UPDATE query_log SET staged = 1 WHERE id = ?1 AND branch = ?2 AND commit_id IS NULL AND staged = 0",
                            params![id, branch],
                        )
                        .map_err(|e| LibError::Store(format!("Failed to stage query {id}: {e}")))?;
                }
                count
            }
        };

        tx.commit()
            .map_err(|e| LibError::Store(format!("Failed to commit stage_queries: {e}")))?;
        Ok(updated)
    }

    fn commit_staged(&self, branch: &str, message: &str) -> Result<CommitRecord, LibError> {
        let mut conn = self.open()?;
        let tx = conn
            .transaction()
            .map_err(|e| LibError::Store(format!("Failed to start transaction: {e}")))?;

        let count: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM query_log WHERE branch = ?1 AND staged = 1 AND commit_id IS NULL",
                params![branch],
                |row| row.get(0),
            )
            .map_err(|e| LibError::Store(format!("Failed to count staged queries: {e}")))?;

        if count == 0 {
            return Err(LibError::Store(
                "Nothing staged to commit. Run 'lib add all' or 'lib add <id>' first.".to_string(),
            ));
        }

        tx.execute(
            "INSERT INTO commits (branch, message, query_count) VALUES (?1, ?2, ?3)",
            params![branch, message, count],
        )
        .map_err(|e| LibError::Store(format!("Failed to insert commit: {e}")))?;
        let commit_id = tx.last_insert_rowid();

        tx.execute(
            "UPDATE query_log SET commit_id = ?1, staged = 0 WHERE branch = ?2 AND staged = 1 AND commit_id IS NULL",
            params![commit_id, branch],
        )
        .map_err(|e| LibError::Store(format!("Failed to link queries to commit: {e}")))?;

        let record = tx
            .query_row(
                "SELECT id, branch, message, query_count, created_at FROM commits WHERE id = ?1",
                params![commit_id],
                |row| {
                    let qc: i64 = row.get(3)?;
                    Ok(CommitRecord {
                        id: row.get(0)?,
                        branch: row.get(1)?,
                        message: row.get(2)?,
                        query_count: qc as usize,
                        created_at: row.get(4)?,
                    })
                },
            )
            .map_err(|e| LibError::Store(format!("Failed to load created commit: {e}")))?;

        tx.commit()
            .map_err(|e| LibError::Store(format!("Failed to commit transaction: {e}")))?;
        Ok(record)
    }

    fn list_commits(&self, branch: &str) -> Result<Vec<CommitRecord>, LibError> {
        let conn = self.open()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, branch, message, query_count, created_at
                 FROM commits WHERE branch = ?1 ORDER BY id ASC",
            )
            .map_err(|e| LibError::Store(format!("Failed to prepare list_commits: {e}")))?;
        let rows = stmt
            .query_map(params![branch], |row| {
                let qc: i64 = row.get(3)?;
                Ok(CommitRecord {
                    id: row.get(0)?,
                    branch: row.get(1)?,
                    message: row.get(2)?,
                    query_count: qc as usize,
                    created_at: row.get(4)?,
                })
            })
            .map_err(|e| LibError::Store(format!("Failed to query commits: {e}")))?;

        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| LibError::Store(format!("Failed to decode commit row: {e}")))?);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db_path(name: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!("lib_test_{name}_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    #[test]
    fn sqlite_store_persists_meta_and_active_branch() {
        let db_path = temp_db_path("store_meta_branch");
        let store = SqliteStore::new(&db_path);
        store.init_schema().unwrap();

        store.set_meta("project_name", "demo").unwrap();
        assert_eq!(store.get_meta("project_name").unwrap().as_deref(), Some("demo"));

        let main_branch = BranchRecord {
            name: "main".to_string(),
            container_name: "lib-demo".to_string(),
            container_id: "1234567890ab".to_string(),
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
        store.save_branch(&main_branch).unwrap();

        let feat_branch = BranchRecord {
            name: "feat/orders".to_string(),
            is_active: false,
            ..main_branch.clone()
        };
        store.save_branch(&feat_branch).unwrap();

        assert_eq!(store.get_active_branch().unwrap().unwrap().name, "main");
        store.set_active_branch("feat/orders").unwrap();
        assert_eq!(store.get_active_branch().unwrap().unwrap().name, "feat/orders");
        assert_eq!(store.list_branches().unwrap().len(), 2);

        let log_id = store
            .append_query_log(&QueryLogEntry {
                branch: "feat/orders".to_string(),
                query_type: "INSERT".to_string(),
                raw_sql: "INSERT INTO orders (user_id, total) VALUES (1, 10.0)".to_string(),
                tables: vec!["orders".to_string()],
                status: "ok".to_string(),
            })
            .unwrap();
        assert!(log_id > 0);
        let logs = store.list_query_log("feat/orders").unwrap();
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].query_type, "INSERT");
        assert_eq!(logs[0].tables, vec!["orders".to_string()]);

        let staged = store.stage_queries("feat/orders", None).unwrap();
        assert_eq!(staged, 1);
        let commit = store.commit_staged("feat/orders", "Add test order").unwrap();
        assert_eq!(commit.query_count, 1);
        assert_eq!(store.list_commits("feat/orders").unwrap().len(), 1);

        let _ = std::fs::remove_file(&db_path);
    }
}
