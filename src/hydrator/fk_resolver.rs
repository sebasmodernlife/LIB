use std::collections::{HashMap, HashSet, VecDeque};

use serde_json::Value;
use tokio_postgres::Client;

use crate::error::LibError;
use crate::hydrator::preseed::{split_schema_table, sync_table_sequences};
use crate::hydrator::schema::{connect_pg, connect_remote_readonly};
use crate::hydrator::HydrationResult;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignKeyEdge {
    pub child_table: String,  // "schema.table"
    pub child_col: String,
    pub parent_table: String, // "schema.table"
    pub parent_col: String,
}

#[derive(Debug, Clone, Default)]
pub struct ForeignKeyGraph {
    pub edges: Vec<ForeignKeyEdge>,
}

impl ForeignKeyGraph {
    pub fn outgoing(&self, child_table: &str) -> Vec<&ForeignKeyEdge> {
        self.edges
            .iter()
            .filter(|e| e.child_table == child_table)
            .collect()
    }

    /// Returns tables in parent-before-child topological order (cycle-safe).
    pub fn topological_order(&self, tables: &[String]) -> Vec<String> {
        let mut in_degree: HashMap<String, usize> = tables.iter().map(|t| (t.clone(), 0)).collect();
        let mut dependents: HashMap<String, Vec<String>> = HashMap::new();

        for edge in &self.edges {
            if edge.child_table == edge.parent_table {
                continue;
            }
            if in_degree.contains_key(&edge.child_table) && in_degree.contains_key(&edge.parent_table) {
                *in_degree.entry(edge.child_table.clone()).or_insert(0) += 1;
                dependents
                    .entry(edge.parent_table.clone())
                    .or_default()
                    .push(edge.child_table.clone());
            }
        }

        let mut queue: VecDeque<String> = in_degree
            .iter()
            .filter(|(_, deg)| **deg == 0)
            .map(|(t, _)| t.clone())
            .collect();
        let mut order = Vec::with_capacity(tables.len());

        while let Some(node) = queue.pop_front() {
            order.push(node.clone());
            if let Some(children) = dependents.get(&node) {
                for child in children {
                    if let Some(deg) = in_degree.get_mut(child) {
                        *deg -= 1;
                        if *deg == 0 {
                            queue.push_back(child.clone());
                        }
                    }
                }
            }
        }

        // Append any remaining nodes (e.g. cycles) so nothing is lost
        for t in tables {
            if !order.contains(t) {
                order.push(t.clone());
            }
        }
        order
    }
}

pub async fn load_fk_graph(remote: &Client) -> Result<ForeignKeyGraph, LibError> {
    let rows = remote
        .query(
            "SELECT
                ns_child.nspname || '.' || cl_child.relname AS child_table,
                att_child.attname AS child_col,
                ns_parent.nspname || '.' || cl_parent.relname AS parent_table,
                att_parent.attname AS parent_col
             FROM pg_constraint c
             JOIN pg_class cl_child ON cl_child.oid = c.conrelid
             JOIN pg_namespace ns_child ON ns_child.oid = cl_child.relnamespace
             JOIN pg_class cl_parent ON cl_parent.oid = c.confrelid
             JOIN pg_namespace ns_parent ON ns_parent.oid = cl_parent.relnamespace
             JOIN pg_attribute att_child ON att_child.attrelid = c.conrelid AND att_child.attnum = c.conkey[1]
             JOIN pg_attribute att_parent ON att_parent.attrelid = c.confrelid AND att_parent.attnum = c.confkey[1]
             WHERE c.contype = 'f' AND ns_child.nspname = 'public'",
            &[],
        )
        .await
        .map_err(|e| LibError::Database(format!("Failed to introspect FK graph: {e}")))?;

    let edges = rows
        .into_iter()
        .map(|r| ForeignKeyEdge {
            child_table: r.get(0),
            child_col: r.get(1),
            parent_table: r.get(2),
            parent_col: r.get(3),
        })
        .collect();

    Ok(ForeignKeyGraph { edges })
}

pub async fn hydrate_query_with_fk(
    remote_url: &str,
    local_url: &str,
    read_only_enforced: bool,
    select_sql: &str,
    target_table: &str,
    max_fk_depth: u8,
) -> Result<HydrationResult, LibError> {
    let remote = connect_remote_readonly(remote_url, read_only_enforced).await?;
    let local = connect_pg(local_url).await?;
    let graph = load_fk_graph(&remote).await?;

    let (schema, table) = split_schema_table(target_table);
    let qualified_target = format!("{schema}.{table}");
    let full_row_sql = widen_select_to_wildcard(select_sql);

    let fetch_sql = format!(
        "SELECT COALESCE(json_agg(t), '[]'::json)::text FROM ({}) t",
        full_row_sql.trim().trim_end_matches(';')
    );
    let row = remote
        .query_one(&fetch_sql, &[])
        .await
        .map_err(|e| LibError::Database(format!("Remote cache-miss fetch failed: {e}")))?;
    let payload_str: String = row.get(0);
    let rows: Vec<Value> = serde_json::from_str(&payload_str)
        .map_err(|e| LibError::Database(format!("Invalid JSON from remote fetch: {e}")))?;

    if rows.is_empty() {
        return Ok(HydrationResult::default());
    }

    // Collect (table_name, row_json) in parent-first insertion order
    let mut ordered_inserts: Vec<(String, Value)> = Vec::new();
    let mut visited: HashSet<String> = HashSet::new();

    for r in rows {
        collect_with_parents(
            &remote,
            &graph,
            &qualified_target,
            r,
            0,
            max_fk_depth,
            &mut visited,
            &mut ordered_inserts,
        )
        .await?;
    }

    // Group consecutive or per-table rows while preserving parent-first order
    let mut tables_touched = Vec::new();
    let mut total_inserted = 0usize;

    for (tbl, row_val) in ordered_inserts {
        let (s, t) = split_schema_table(&tbl);
        let q = format!("\"{s}\".\"{t}\"");
        let arr_json = serde_json::to_string(&[row_val])
            .map_err(|e| LibError::Database(format!("Failed to serialize row: {e}")))?;
        let insert_sql = format!(
            "INSERT INTO {q} SELECT * FROM json_populate_recordset(NULL::{q}, $1::text::json) ON CONFLICT DO NOTHING"
        );
        let n = local
            .execute(&insert_sql, &[&arr_json])
            .await
            .map_err(|e| LibError::Database(format!("Failed to insert hydrated row into {q}: {e}")))?;
        total_inserted += n as usize;
        if !tables_touched.contains(&tbl) {
            tables_touched.push(tbl);
        }
    }

    for tbl in &tables_touched {
        let (s, t) = split_schema_table(tbl);
        sync_table_sequences(&local, s, t).await?;
    }

    Ok(HydrationResult {
        rows_hydrated: total_inserted,
        tables_touched,
    })
}

#[allow(clippy::too_many_arguments)]
fn collect_with_parents<'a>(
    remote: &'a Client,
    graph: &'a ForeignKeyGraph,
    table: &'a str,
    row: Value,
    depth: u8,
    max_depth: u8,
    visited: &'a mut HashSet<String>,
    out: &'a mut Vec<(String, Value)>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), LibError>> + Send + 'a>> {
    Box::pin(async move {
        let row_key = format!("{table}:{}", row);
        if !visited.insert(row_key) {
            return Ok(());
        }

        if depth < max_depth {
            for edge in graph.outgoing(table) {
                if let Some(fk_val) = row.get(&edge.child_col) {
                    if fk_val.is_null() {
                        continue;
                    }
                    let fk_literal = json_value_to_sql_literal(fk_val);
                    let (ps, pt) = split_schema_table(&edge.parent_table);
                    let parent_sql = format!(
                        "SELECT COALESCE(json_agg(t), '[]'::json)::text FROM (SELECT * FROM \"{ps}\".\"{pt}\" WHERE \"{}\" = {fk_literal} LIMIT 1) t",
                        edge.parent_col
                    );
                    let parent_row_str: String = remote
                        .query_one(&parent_sql, &[])
                        .await
                        .map_err(|e| {
                            LibError::Database(format!(
                                "Failed fetching parent {} for {table}: {e}",
                                edge.parent_table
                            ))
                        })?
                        .get(0);
                    let parent_rows: Vec<Value> = serde_json::from_str(&parent_row_str)
                        .map_err(|e| LibError::Database(format!("Invalid parent JSON: {e}")))?;

                    for p_row in parent_rows {
                        collect_with_parents(
                            remote,
                            graph,
                            &edge.parent_table,
                            p_row,
                            depth + 1,
                            max_depth,
                            visited,
                            out,
                        )
                        .await?;
                    }
                }
            }
        }

        out.push((table.to_string(), row));
        Ok(())
    })
}

fn widen_select_to_wildcard(sql: &str) -> String {
    let dialect = sqlparser::dialect::PostgreSqlDialect {};
    if let Ok(mut stmts) = sqlparser::parser::Parser::parse_sql(&dialect, sql) {
        if let Some(sqlparser::ast::Statement::Query(ref mut q)) = stmts.first_mut() {
            if let sqlparser::ast::SetExpr::Select(ref mut sel) = *q.body {
                sel.projection = vec![sqlparser::ast::SelectItem::Wildcard(
                    sqlparser::ast::WildcardAdditionalOptions::default(),
                )];
                return q.to_string();
            }
        }
    }
    sql.to_string()
}

fn json_value_to_sql_literal(val: &Value) -> String {
    match val {
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::String(s) => format!("'{}'", s.replace('\'', "''")),
        other => format!("'{}'", other.to_string().replace('\'', "''")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topological_order_places_parents_before_children() {
        let graph = ForeignKeyGraph {
            edges: vec![
                ForeignKeyEdge {
                    child_table: "public.orders".to_string(),
                    child_col: "user_id".to_string(),
                    parent_table: "public.users".to_string(),
                    parent_col: "id".to_string(),
                },
                ForeignKeyEdge {
                    child_table: "public.users".to_string(),
                    child_col: "country_id".to_string(),
                    parent_table: "public.countries".to_string(),
                    parent_col: "id".to_string(),
                },
            ],
        };
        let tables = vec![
            "public.orders".to_string(),
            "public.users".to_string(),
            "public.countries".to_string(),
        ];
        let order = graph.topological_order(&tables);
        let pos = |name: &str| order.iter().position(|t| t == name).unwrap();
        assert!(pos("public.countries") < pos("public.users"));
        assert!(pos("public.users") < pos("public.orders"));
    }
}
