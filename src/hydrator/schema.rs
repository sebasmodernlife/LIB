use tokio_postgres::{Client, NoTls};

use crate::error::LibError;

#[derive(Debug, Clone, Default)]
pub struct SchemaSyncReport {
    pub sequences_created: usize,
    pub tables_created: usize,
    pub constraints_applied: usize,
    pub views_created: usize,
    pub functions_created: usize,
}

pub async fn connect_pg(url: &str) -> Result<Client, LibError> {
    let (client, conn) = tokio_postgres::connect(url, NoTls)
        .await
        .map_err(|e| LibError::Database(format!("Failed to connect to PostgreSQL: {e}")))?;
    tokio::spawn(async move {
        if let Err(e) = conn.await {
            tracing::error!("PostgreSQL connection error: {e}");
        }
    });
    Ok(client)
}

pub async fn connect_remote_readonly(url: &str, enforce_readonly: bool) -> Result<Client, LibError> {
    let client = connect_pg(url).await?;
    if enforce_readonly {
        client
            .batch_execute("SET default_transaction_read_only = on;")
            .await
            .map_err(|e| {
                LibError::Database(format!("Failed to enforce READ ONLY on remote: {e}"))
            })?;
    }
    Ok(client)
}

pub async fn extract_schema_ddl(remote: &Client) -> Result<(Vec<String>, SchemaSyncReport), LibError> {
    let mut ddl = Vec::new();
    let mut report = SchemaSyncReport::default();

    // 1. Sequences in public schema
    let seq_rows = remote
        .query(
            "SELECT c.relname
             FROM pg_class c
             JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = 'public' AND c.relkind = 'S'
             ORDER BY c.relname",
            &[],
        )
        .await
        .map_err(|e| LibError::Database(format!("Failed to introspect sequences: {e}")))?;

    for row in seq_rows {
        let seq_name: String = row.get(0);
        ddl.push(format!(
            "CREATE SEQUENCE IF NOT EXISTS public.\"{seq_name}\";"
        ));
        report.sequences_created += 1;
    }

    // 2. Base tables + columns
    let table_rows = remote
        .query(
            "SELECT c.oid, c.relname
             FROM pg_class c
             JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = 'public' AND c.relkind = 'r'
             ORDER BY c.relname",
            &[],
        )
        .await
        .map_err(|e| LibError::Database(format!("Failed to introspect tables: {e}")))?;

    let mut table_names = Vec::new();
    for row in table_rows {
        let table_oid: u32 = row.get(0);
        let table_name: String = row.get(1);
        table_names.push(table_name.clone());

        let col_rows = remote
            .query(
                "SELECT
                    a.attname,
                    pg_catalog.format_type(a.atttypid, a.atttypmod) AS data_type,
                    a.attnotnull,
                    pg_catalog.pg_get_expr(d.adbin, d.adrelid) AS default_expr
                 FROM pg_attribute a
                 LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
                 WHERE a.attrelid = $1 AND a.attnum > 0 AND NOT a.attisdropped
                 ORDER BY a.attnum",
                &[&table_oid],
            )
            .await
            .map_err(|e| {
                LibError::Database(format!(
                    "Failed to introspect columns for '{table_name}': {e}"
                ))
            })?;

        let mut col_defs = Vec::new();
        for col in col_rows {
            let col_name: String = col.get(0);
            let data_type: String = col.get(1);
            let not_null: bool = col.get(2);
            let default_expr: Option<String> = col.get(3);

            let mut def = format!("\"{col_name}\" {data_type}");
            if let Some(expr) = default_expr {
                def.push_str(&format!(" DEFAULT {expr}"));
            }
            if not_null {
                def.push_str(" NOT NULL");
            }
            col_defs.push(def);
        }

        ddl.push(format!(
            "CREATE TABLE IF NOT EXISTS public.\"{table_name}\" (\n    {}\n);",
            col_defs.join(",\n    ")
        ));
        report.tables_created += 1;
    }

    // 3. Constraints: Primary Keys & Unique first, then Foreign Keys & Checks
    let constraint_rows = remote
        .query(
            "SELECT
                cl.relname AS table_name,
                c.conname AS constraint_name,
                c.contype::text AS contype,
                pg_catalog.pg_get_constraintdef(c.oid, true) AS condef
             FROM pg_constraint c
             JOIN pg_class cl ON cl.oid = c.conrelid
             JOIN pg_namespace n ON n.oid = cl.relnamespace
             WHERE n.nspname = 'public' AND cl.relkind = 'r'
             ORDER BY
                CASE c.contype WHEN 'p' THEN 1 WHEN 'u' THEN 2 WHEN 'c' THEN 3 WHEN 'f' THEN 4 ELSE 5 END,
                cl.relname, c.conname",
            &[],
        )
        .await
        .map_err(|e| LibError::Database(format!("Failed to introspect constraints: {e}")))?;

    for row in constraint_rows {
        let table_name: String = row.get(0);
        let con_name: String = row.get(1);
        let con_def: String = row.get(3);

        ddl.push(format!(
            "DO $$ BEGIN
                IF NOT EXISTS (
                    SELECT 1 FROM pg_constraint WHERE conname = '{con_name}'
                ) THEN
                    ALTER TABLE public.\"{table_name}\" ADD CONSTRAINT \"{con_name}\" {con_def};
                END IF;
            END $$;"
        ));
        report.constraints_applied += 1;
    }

    // 4. Views
    let view_rows = remote
        .query(
            "SELECT c.relname, pg_catalog.pg_get_viewdef(c.oid, true)
             FROM pg_class c
             JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = 'public' AND c.relkind = 'v'
             ORDER BY c.relname",
            &[],
        )
        .await
        .map_err(|e| LibError::Database(format!("Failed to introspect views: {e}")))?;

    for row in view_rows {
        let view_name: String = row.get(0);
        let view_sql: String = row.get(1);
        ddl.push(format!(
            "CREATE OR REPLACE VIEW public.\"{view_name}\" AS {view_sql}"
        ));
        report.views_created += 1;
    }

    // 5. Functions & Stored Procedures
    let fn_rows = remote
        .query(
            "SELECT pg_catalog.pg_get_functiondef(p.oid)
             FROM pg_proc p
             JOIN pg_namespace n ON n.oid = p.pronamespace
             WHERE n.nspname = 'public' AND p.prokind IN ('f', 'p')
             ORDER BY p.proname",
            &[],
        )
        .await
        .map_err(|e| LibError::Database(format!("Failed to introspect functions: {e}")))?;

    for row in fn_rows {
        let fn_def: String = row.get(0);
        ddl.push(format!("{fn_def};"));
        report.functions_created += 1;
    }

    Ok((ddl, report))
}

pub async fn sync_schema(
    remote_url: &str,
    local_url: &str,
    read_only_enforced: bool,
) -> Result<SchemaSyncReport, LibError> {
    let remote = connect_remote_readonly(remote_url, read_only_enforced).await?;
    let (ddl_statements, report) = extract_schema_ddl(&remote).await?;

    let local = connect_pg(local_url).await?;
    for stmt in ddl_statements {
        local.batch_execute(&stmt).await.map_err(|e| {
            LibError::Database(format!("Failed to apply local DDL:\n{stmt}\nError: {e}"))
        })?;
    }

    Ok(report)
}
