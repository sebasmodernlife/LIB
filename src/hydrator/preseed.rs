use crate::config::PreseedTable;
use crate::error::LibError;
use crate::hydrator::schema::{connect_pg, connect_remote_readonly};

#[derive(Debug, Clone, Default)]
pub struct PreseedReport {
    pub tables_seeded: usize,
    pub total_rows_inserted: u64,
    pub details: Vec<(String, u64)>,
}

pub fn split_schema_table(name: &str) -> (&str, &str) {
    match name.split_once('.') {
        Some((schema, table)) => (schema.trim(), table.trim()),
        None => ("public", name.trim()),
    }
}

pub async fn sync_table_sequences(local: &tokio_postgres::Client, schema: &str, table: &str) -> Result<(), LibError> {
    let qualified = format!("\"{schema}\".\"{table}\"");
    let seq_rows = local
        .query(
            "SELECT
                a.attname,
                COALESCE(
                    pg_get_serial_sequence($1, a.attname),
                    substring(pg_get_expr(d.adbin, d.adrelid) from 'nextval\\(''([^'']+)''')
                ) AS seq_name
             FROM pg_attribute a
             JOIN pg_class c ON c.oid = a.attrelid
             JOIN pg_namespace n ON n.oid = c.relnamespace
             LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
             WHERE n.nspname = $2 AND c.relname = $3 AND a.attnum > 0 AND NOT a.attisdropped",
            &[&format!("{schema}.{table}"), &schema, &table],
        )
        .await
        .map_err(|e| LibError::Database(format!("Failed to inspect sequences for {qualified}: {e}")))?;

    for row in seq_rows {
        let col_name: String = row.get(0);
        let seq_name: Option<String> = row.get(1);
        if let Some(seq) = seq_name {
            let sql = format!(
                "SELECT setval($1::text::regclass, COALESCE((SELECT MAX(\"{col_name}\") FROM {qualified}), 1), EXISTS (SELECT 1 FROM {qualified}))"
            );
            local
                .query_one(&sql, &[&seq])
                .await
                .map_err(|e| LibError::Database(format!("Failed to sync sequence '{seq}': {e}")))?;
        }
    }
    Ok(())
}

pub async fn preseed_tables(
    remote_url: &str,
    local_url: &str,
    read_only_enforced: bool,
    tables: &[PreseedTable],
) -> Result<PreseedReport, LibError> {
    let mut report = PreseedReport::default();
    if tables.is_empty() {
        return Ok(report);
    }

    let remote = connect_remote_readonly(remote_url, read_only_enforced).await?;
    let local = connect_pg(local_url).await?;

    for entry in tables {
        let (schema, table) = split_schema_table(&entry.name);
        let qualified = format!("\"{schema}\".\"{table}\"");
        let limit_i64 = i64::try_from(entry.limit).unwrap_or(i64::MAX);

        let fetch_sql = format!(
            "SELECT COALESCE(json_agg(t), '[]'::json)::text FROM (SELECT * FROM {qualified} LIMIT $1) t"
        );
        let row = remote
            .query_one(&fetch_sql, &[&limit_i64])
            .await
            .map_err(|e| LibError::Database(format!("Failed to fetch preseed rows from {qualified}: {e}")))?;
        let payload_json: String = row.get(0);

        let insert_sql = format!(
            "INSERT INTO {qualified} SELECT * FROM json_populate_recordset(NULL::{qualified}, $1::text::json) ON CONFLICT DO NOTHING"
        );
        let inserted = local
            .execute(&insert_sql, &[&payload_json])
            .await
            .map_err(|e| LibError::Database(format!("Failed to insert preseed rows into {qualified}: {e}")))?;

        sync_table_sequences(&local, schema, table).await?;

        report.tables_seeded += 1;
        report.total_rows_inserted += inserted;
        report.details.push((entry.name.clone(), inserted));
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_schema_table_defaults_to_public() {
        assert_eq!(split_schema_table("countries"), ("public", "countries"));
        assert_eq!(split_schema_table("app.users"), ("app", "users"));
    }
}
