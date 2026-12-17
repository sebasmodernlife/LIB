use std::collections::BTreeSet;

use sqlparser::ast::{
    Expr, FromTable, Query, SetExpr, Statement, TableFactor, TableWithJoins, Value,
};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::parser::Parser;

use crate::error::LibError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryKind {
    Ddl,
    Insert,
    Update,
    Delete,
    Select,
    Other,
}

impl QueryKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ddl => "DDL",
            Self::Insert => "INSERT",
            Self::Update => "UPDATE",
            Self::Delete => "DELETE",
            Self::Select => "SELECT",
            Self::Other => "OTHER",
        }
    }
}

#[derive(Debug, Clone)]
pub struct AnalyzedQuery {
    pub kind: QueryKind,
    pub tables: Vec<String>,
    pub rewritten_sql: String,
    pub limit_applied: bool,
    pub has_where: bool,
}

pub fn analyze_and_rewrite(raw_sql: &str, default_limit: u64) -> Result<AnalyzedQuery, LibError> {
    let trimmed = raw_sql.trim();
    if trimmed.is_empty() {
        return Ok(AnalyzedQuery {
            kind: QueryKind::Other,
            tables: Vec::new(),
            rewritten_sql: raw_sql.to_string(),
            limit_applied: false,
            has_where: false,
        });
    }

    let dialect = PostgreSqlDialect {};
    let mut statements = match Parser::parse_sql(&dialect, trimmed) {
        Ok(stmts) => stmts,
        Err(_) => {
            // Preserve non-standard or PL/pgSQL dollar-quoted DDL/DML without failing the session
            return Ok(AnalyzedQuery {
                kind: classify_by_prefix(trimmed),
                tables: Vec::new(),
                rewritten_sql: raw_sql.to_string(),
                limit_applied: false,
                has_where: false,
            });
        }
    };

    if statements.is_empty() {
        return Ok(AnalyzedQuery {
            kind: QueryKind::Other,
            tables: Vec::new(),
            rewritten_sql: raw_sql.to_string(),
            limit_applied: false,
            has_where: false,
        });
    }

    let mut kind = QueryKind::Other;
    let mut tables_set = BTreeSet::new();
    let mut limit_applied = false;
    let mut has_where = false;

    for (idx, stmt) in statements.iter_mut().enumerate() {
        let stmt_kind = classify_statement(stmt);
        if idx == 0 {
            kind = stmt_kind;
        }

        collect_tables(stmt, &mut tables_set);

        if let Statement::Query(query) = stmt {
            if query_has_where(query) {
                has_where = true;
            }
            if default_limit > 0
                && query.limit.is_none()
                && query.fetch.is_none()
                && !tables_set.is_empty()
                && !is_catalog_only(&tables_set)
            {
                query.limit = Some(Expr::Value(Value::Number(default_limit.to_string(), false)));
                limit_applied = true;
            }
        }
    }

    let rewritten_sql = if limit_applied {
        statements
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; ")
    } else {
        raw_sql.to_string()
    };

    Ok(AnalyzedQuery {
        kind,
        tables: tables_set.into_iter().collect(),
        rewritten_sql,
        limit_applied,
        has_where,
    })
}

fn classify_by_prefix(trimmed: &str) -> QueryKind {
    let upper = trimmed.to_ascii_uppercase();
    if upper.starts_with("CREATE ")
        || upper.starts_with("ALTER ")
        || upper.starts_with("DROP ")
        || upper.starts_with("TRUNCATE ")
    {
        QueryKind::Ddl
    } else if upper.starts_with("INSERT ") {
        QueryKind::Insert
    } else if upper.starts_with("UPDATE ") {
        QueryKind::Update
    } else if upper.starts_with("DELETE ") {
        QueryKind::Delete
    } else if upper.starts_with("SELECT ") {
        QueryKind::Select
    } else {
        QueryKind::Other
    }
}

fn classify_statement(stmt: &Statement) -> QueryKind {
    match stmt {
        Statement::Query(_) => QueryKind::Select,
        Statement::Insert(_) => QueryKind::Insert,
        Statement::Update { .. } => QueryKind::Update,
        Statement::Delete(_) => QueryKind::Delete,
        Statement::CreateTable(_)
        | Statement::CreateView { .. }
        | Statement::CreateIndex(_)
        | Statement::CreateFunction(_)
        | Statement::CreateProcedure { .. }
        | Statement::CreateSequence { .. }
        | Statement::CreateSchema { .. }
        | Statement::CreateType { .. }
        | Statement::AlterTable { .. }
        | Statement::AlterIndex { .. }
        | Statement::AlterView { .. }
        | Statement::Drop { .. }
        | Statement::Truncate { .. } => QueryKind::Ddl,
        _ => QueryKind::Other,
    }
}

fn collect_tables(stmt: &Statement, out: &mut BTreeSet<String>) {
    match stmt {
        Statement::Query(q) => collect_query_tables(q, out),
        Statement::Insert(ins) => {
            out.insert(ins.table_name.to_string().replace('"', ""));
            if let Some(src) = &ins.source {
                collect_query_tables(src, out);
            }
        }
        Statement::Update { table, .. } => {
            collect_table_with_joins(table, out);
        }
        Statement::Delete(del) => {
            let tables = match &del.from {
                FromTable::WithFromKeyword(t) | FromTable::WithoutKeyword(t) => t,
            };
            for twj in tables {
                collect_table_with_joins(twj, out);
            }
        }
        Statement::CreateTable(ct) => {
            out.insert(ct.name.to_string().replace('"', ""));
        }
        Statement::AlterTable { name, .. } => {
            out.insert(name.to_string().replace('"', ""));
        }
        Statement::CreateView { name, query, .. } => {
            out.insert(name.to_string().replace('"', ""));
            collect_query_tables(query, out);
        }
        Statement::Drop { names, .. } => {
            for n in names {
                out.insert(n.to_string().replace('"', ""));
            }
        }
        _ => {}
    }
}

fn collect_query_tables(query: &Query, out: &mut BTreeSet<String>) {
    if let Some(with) = &query.with {
        for cte in &with.cte_tables {
            collect_query_tables(&cte.query, out);
        }
    }
    collect_set_expr_tables(&query.body, out);
}

fn collect_set_expr_tables(body: &SetExpr, out: &mut BTreeSet<String>) {
    match body {
        SetExpr::Select(sel) => {
            for twj in &sel.from {
                collect_table_with_joins(twj, out);
            }
        }
        SetExpr::Query(q) => collect_query_tables(q, out),
        SetExpr::SetOperation { left, right, .. } => {
            collect_set_expr_tables(left, out);
            collect_set_expr_tables(right, out);
        }
        _ => {}
    }
}

fn collect_table_with_joins(twj: &TableWithJoins, out: &mut BTreeSet<String>) {
    collect_table_factor(&twj.relation, out);
    for join in &twj.joins {
        collect_table_factor(&join.relation, out);
    }
}

fn collect_table_factor(tf: &TableFactor, out: &mut BTreeSet<String>) {
    match tf {
        TableFactor::Table { name, .. } => {
            let clean = name.to_string().replace('"', "");
            if !clean.is_empty() {
                out.insert(clean);
            }
        }
        TableFactor::Derived { subquery, .. } => collect_query_tables(subquery, out),
        TableFactor::NestedJoin {
            table_with_joins, ..
        } => collect_table_with_joins(table_with_joins, out),
        _ => {}
    }
}

fn query_has_where(query: &Query) -> bool {
    if let SetExpr::Select(select) = query.body.as_ref() {
        return select.selection.is_some();
    }
    false
}

fn is_catalog_only(tables: &BTreeSet<String>) -> bool {
    tables.iter().all(|t| {
        let lower = t.to_ascii_lowercase();
        lower.starts_with("pg_") || lower.starts_with("information_schema.")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn injects_limit_on_unbounded_select() {
        let res = analyze_and_rewrite("SELECT * FROM orders", 100).unwrap();
        assert_eq!(res.kind, QueryKind::Select);
        assert_eq!(res.tables, vec!["orders".to_string()]);
        assert!(res.limit_applied);
        assert!(!res.has_where);
        assert!(res.rewritten_sql.contains("LIMIT 100"));
    }

    #[test]
    fn preserves_existing_limit_and_detects_where() {
        let res = analyze_and_rewrite("SELECT * FROM orders WHERE id = 220 LIMIT 10", 100).unwrap();
        assert_eq!(res.kind, QueryKind::Select);
        assert_eq!(res.tables, vec!["orders".to_string()]);
        assert!(!res.limit_applied);
        assert!(res.has_where);
        assert_eq!(res.rewritten_sql, "SELECT * FROM orders WHERE id = 220 LIMIT 10");
    }

    #[test]
    fn skips_limit_on_catalog_or_tableless_queries() {
        let res1 = analyze_and_rewrite("SELECT 1", 100).unwrap();
        assert!(!res1.limit_applied);

        let res2 = analyze_and_rewrite("SELECT * FROM pg_catalog.pg_tables", 100).unwrap();
        assert!(!res2.limit_applied);
    }

    #[test]
    fn classifies_ddl_and_dml_and_extracts_tables() {
        let ddl = analyze_and_rewrite("CREATE TABLE items (id INT PRIMARY KEY)", 100).unwrap();
        assert_eq!(ddl.kind, QueryKind::Ddl);
        assert_eq!(ddl.tables, vec!["items".to_string()]);

        let ins = analyze_and_rewrite("INSERT INTO users (email) VALUES ('a@b.com')", 100).unwrap();
        assert_eq!(ins.kind, QueryKind::Insert);
        assert_eq!(ins.tables, vec!["users".to_string()]);

        let upd = analyze_and_rewrite("UPDATE orders SET status = 'shipped' WHERE id = 1", 100).unwrap();
        assert_eq!(upd.kind, QueryKind::Update);
        assert_eq!(upd.tables, vec!["orders".to_string()]);

        let del = analyze_and_rewrite("DELETE FROM order_items WHERE order_id = 1", 100).unwrap();
        assert_eq!(del.kind, QueryKind::Delete);
        assert_eq!(del.tables, vec!["order_items".to_string()]);

        let proc_ddl = analyze_and_rewrite(
            "CREATE OR REPLACE PROCEDURE sp_test() LANGUAGE plpgsql AS $$ BEGIN NULL; END; $$",
            100,
        )
        .unwrap();
        assert_eq!(proc_ddl.kind, QueryKind::Ddl);
    }
}
