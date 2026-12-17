use crate::store::QueryLogRecord;

#[derive(Debug, Clone)]
pub struct SummaryDocOptions {
    pub branch: String,
    pub types: Vec<String>,
    pub selected_ids: Option<Vec<i64>>,
    pub only_committed: bool,
    pub transactional: bool,
}

impl Default for SummaryDocOptions {
    fn default() -> Self {
        Self {
            branch: "main".to_string(),
            types: Vec::new(),
            selected_ids: None,
            only_committed: false,
            transactional: true,
        }
    }
}

fn type_priority(query_type: &str) -> u8 {
    match query_type.to_ascii_uppercase().as_str() {
        "DDL" => 1,
        "INSERT" => 2,
        "UPDATE" => 3,
        "DELETE" => 4,
        "SELECT" => 5,
        _ => 6,
    }
}

pub fn filter_and_order_queries<'a>(
    logs: &'a [QueryLogRecord],
    opts: &SummaryDocOptions,
) -> Vec<&'a QueryLogRecord> {
    let allowed_types: Vec<String> = if opts.types.is_empty() {
        vec![
            "DDL".to_string(),
            "INSERT".to_string(),
            "UPDATE".to_string(),
            "DELETE".to_string(),
        ]
    } else {
        opts.types
            .iter()
            .map(|t| t.trim().to_ascii_uppercase())
            .filter(|t| !t.is_empty())
            .collect()
    };

    let mut filtered: Vec<&QueryLogRecord> = logs
        .iter()
        .filter(|q| q.status == "ok")
        .filter(|q| !opts.only_committed || q.commit_id.is_some())
        .filter(|q| allowed_types.contains(&q.query_type.to_ascii_uppercase()))
        .filter(|q| match &opts.selected_ids {
            Some(ids) => ids.contains(&q.id),
            None => true,
        })
        .collect();

    // Stable sort by DBA safety rank (DDL -> INSERT -> UPDATE -> DELETE -> SELECT)
    // preserving chronological ID order within each rank.
    filtered.sort_by_key(|q| (type_priority(&q.query_type), q.id));
    filtered
}

pub fn render_summary_sql(logs: &[QueryLogRecord], opts: &SummaryDocOptions) -> String {
    let ordered = filter_and_order_queries(logs, opts);
    let mut out = String::new();
    out.push_str("-- ============================================================\n");
    out.push_str("-- LIB (Let It Be) · Deployment Summary Script\n");
    out.push_str(&format!("-- Branch        : {}\n", opts.branch));
    out.push_str(&format!("-- Statements    : {}\n", ordered.len()));
    out.push_str(&format!("-- Transactional : {}\n", opts.transactional));
    out.push_str("-- ============================================================\n\n");

    if ordered.is_empty() {
        out.push_str("-- (No matching statements found)\n");
        return out;
    }

    if opts.transactional {
        out.push_str("BEGIN;\n\n");
    }

    let mut current_section: Option<&str> = None;
    for q in ordered {
        let section = if q.query_type.eq_ignore_ascii_case("DDL") {
            "DDL Statements"
        } else if q.query_type.eq_ignore_ascii_case("SELECT") {
            "SELECT Statements"
        } else {
            "DML Statements"
        };

        if current_section != Some(section) {
            out.push_str(&format!("-- --- {section} ---\n"));
            current_section = Some(section);
        }

        let trimmed = q.raw_sql.trim();
        out.push_str(&format!("-- [#{}] {}\n", q.id, q.query_type));
        out.push_str(trimmed);
        if !trimmed.ends_with(';') {
            out.push(';');
        }
        out.push_str("\n\n");
    }

    if opts.transactional {
        out.push_str("COMMIT;\n");
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_log(id: i64, qtype: &str, sql: &str, status: &str) -> QueryLogRecord {
        QueryLogRecord {
            id,
            branch: "main".to_string(),
            query_type: qtype.to_string(),
            raw_sql: sql.to_string(),
            tables: vec!["orders".to_string()],
            status: status.to_string(),
            staged: false,
            commit_id: Some(1),
            created_at: "2026-12-16 00:00:00".to_string(),
        }
    }

    #[test]
    fn orders_ddl_before_dml_and_excludes_select_and_errors_by_default() {
        let logs = vec![
            mk_log(1, "SELECT", "SELECT * FROM orders", "ok"),
            mk_log(2, "INSERT", "INSERT INTO orders (id) VALUES (1)", "ok"),
            mk_log(3, "DDL", "CREATE TABLE audit (id INT)", "ok"),
            mk_log(4, "UPDATE", "UPDATE orders SET status = 'done'", "error"),
            mk_log(5, "DELETE", "DELETE FROM orders WHERE id = 99", "ok"),
        ];

        let sql = render_summary_sql(&logs, &SummaryDocOptions::default());
        assert!(sql.starts_with("--"));
        assert!(sql.contains("BEGIN;"));
        assert!(sql.contains("COMMIT;"));
        assert!(!sql.contains("SELECT * FROM orders"));
        assert!(!sql.contains("status = 'done'"));

        let pos_ddl = sql.find("CREATE TABLE audit").unwrap();
        let pos_ins = sql.find("INSERT INTO orders").unwrap();
        let pos_del = sql.find("DELETE FROM orders").unwrap();
        assert!(pos_ddl < pos_ins);
        assert!(pos_ins < pos_del);
    }

    #[test]
    fn respects_type_filter_selected_ids_and_non_transactional() {
        let logs = vec![
            mk_log(10, "DDL", "CREATE TABLE t1 (id INT)", "ok"),
            mk_log(11, "INSERT", "INSERT INTO t1 VALUES (1)", "ok"),
            mk_log(12, "INSERT", "INSERT INTO t1 VALUES (2)", "ok"),
        ];

        let opts = SummaryDocOptions {
            branch: "feat/x".to_string(),
            types: vec!["insert".to_string()],
            selected_ids: Some(vec![12]),
            only_committed: true,
            transactional: false,
        };
        let sql = render_summary_sql(&logs, &opts);
        assert!(!sql.contains("BEGIN;"));
        assert!(!sql.contains("COMMIT;"));
        assert!(!sql.contains("CREATE TABLE t1"));
        assert!(!sql.contains("VALUES (1)"));
        assert!(sql.contains("VALUES (2);"));
    }
}
