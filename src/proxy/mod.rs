pub mod wire;

use std::sync::Arc;

use async_trait::async_trait;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};

use crate::error::LibError;
use crate::hydrator::HydrationResult;
use crate::proxy::wire::{
    read_pg_frame, read_startup_packet, write_pg_frame, PgFrame, StartupPacket,
};
use crate::sql_analyzer::{AnalyzedQuery, QueryKind};

#[derive(Debug, Clone)]
pub struct QueryContext {
    pub branch: String,
    pub session_id: String,
}

#[derive(Debug, Clone)]
pub struct InterceptedQuery {
    pub analyzed: AnalyzedQuery,
}

#[derive(Debug, Clone)]
pub struct QueryExecutionRecord {
    pub analyzed: AnalyzedQuery,
    pub raw_sql: String,
    pub rows_returned: usize,
    pub status: String,
}

#[async_trait]
pub trait QueryInterceptor: Send + Sync {
    async fn before_query(&self, ctx: &QueryContext, raw_sql: &str) -> Result<InterceptedQuery, LibError>;
    async fn on_empty_select(
        &self,
        ctx: &QueryContext,
        parsed: &AnalyzedQuery,
    ) -> Result<HydrationResult, LibError>;
    async fn after_query(
        &self,
        ctx: &QueryContext,
        record: &QueryExecutionRecord,
    ) -> Result<(), LibError>;
}

#[derive(Debug, Default)]
pub struct PassthroughInterceptor;

#[async_trait]
impl QueryInterceptor for PassthroughInterceptor {
    async fn before_query(
        &self,
        _ctx: &QueryContext,
        raw_sql: &str,
    ) -> Result<InterceptedQuery, LibError> {
        Ok(InterceptedQuery {
            analyzed: AnalyzedQuery {
                kind: QueryKind::Other,
                tables: Vec::new(),
                rewritten_sql: raw_sql.to_string(),
                limit_applied: false,
                has_where: false,
            },
        })
    }

    async fn on_empty_select(
        &self,
        _ctx: &QueryContext,
        _parsed: &AnalyzedQuery,
    ) -> Result<HydrationResult, LibError> {
        Ok(HydrationResult::default())
    }

    async fn after_query(
        &self,
        _ctx: &QueryContext,
        _record: &QueryExecutionRecord,
    ) -> Result<(), LibError> {
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct SqlRewriteInterceptor {
    pub default_select_limit: u64,
}

#[async_trait]
impl QueryInterceptor for SqlRewriteInterceptor {
    async fn before_query(
        &self,
        _ctx: &QueryContext,
        raw_sql: &str,
    ) -> Result<InterceptedQuery, LibError> {
        let analyzed = crate::sql_analyzer::analyze_and_rewrite(raw_sql, self.default_select_limit)?;
        Ok(InterceptedQuery { analyzed })
    }

    async fn on_empty_select(
        &self,
        _ctx: &QueryContext,
        _parsed: &AnalyzedQuery,
    ) -> Result<HydrationResult, LibError> {
        Ok(HydrationResult::default())
    }

    async fn after_query(
        &self,
        _ctx: &QueryContext,
        _record: &QueryExecutionRecord,
    ) -> Result<(), LibError> {
        Ok(())
    }
}

#[derive(Clone)]
pub struct LazyHydrationInterceptor {
    pub remote_url: String,
    pub local_url: String,
    pub read_only_enforced: bool,
    pub default_select_limit: u64,
    pub enable_lazy_hydration: bool,
    pub max_fk_depth: u8,
    pub store: Option<Arc<dyn crate::store::StateStore>>,
}

#[async_trait]
impl QueryInterceptor for LazyHydrationInterceptor {
    async fn before_query(
        &self,
        _ctx: &QueryContext,
        raw_sql: &str,
    ) -> Result<InterceptedQuery, LibError> {
        let analyzed = crate::sql_analyzer::analyze_and_rewrite(raw_sql, self.default_select_limit)?;
        Ok(InterceptedQuery { analyzed })
    }

    async fn on_empty_select(
        &self,
        _ctx: &QueryContext,
        parsed: &AnalyzedQuery,
    ) -> Result<HydrationResult, LibError> {
        if !self.enable_lazy_hydration
            || parsed.kind != QueryKind::Select
            || !parsed.has_where
            || parsed.tables.is_empty()
        {
            return Ok(HydrationResult::default());
        }

        let target_table = &parsed.tables[0];
        crate::hydrator::hydrate_query_with_fk(
            &self.remote_url,
            &self.local_url,
            self.read_only_enforced,
            &parsed.rewritten_sql,
            target_table,
            self.max_fk_depth,
        )
        .await
    }

    async fn after_query(
        &self,
        ctx: &QueryContext,
        record: &QueryExecutionRecord,
    ) -> Result<(), LibError> {
        if let Some(store) = &self.store {
            if !record.raw_sql.trim().is_empty() {
                store.append_query_log(&crate::store::QueryLogEntry {
                    branch: ctx.branch.clone(),
                    query_type: record.analyzed.kind.as_str().to_string(),
                    raw_sql: record.raw_sql.clone(),
                    tables: record.analyzed.tables.clone(),
                    status: record.status.clone(),
                })?;
            }
        }
        Ok(())
    }
}

pub async fn start_proxy(
    listen_addr: &str,
    upstream_addr: &str,
    branch: String,
    interceptor: Arc<dyn QueryInterceptor>,
) -> Result<(), LibError> {
    let listener = TcpListener::bind(listen_addr)
        .await
        .map_err(|e| LibError::Proxy(format!("Failed to bind proxy on '{listen_addr}': {e}")))?;
    serve_proxy(listener, upstream_addr.to_string(), branch, interceptor).await
}

pub async fn serve_proxy(
    listener: TcpListener,
    upstream_addr: String,
    branch: String,
    interceptor: Arc<dyn QueryInterceptor>,
) -> Result<(), LibError> {
    let mut session_seq: u64 = 0;
    loop {
        let (client, peer) = listener
            .accept()
            .await
            .map_err(|e| LibError::Proxy(format!("Accept error: {e}")))?;
        session_seq += 1;
        let ctx = QueryContext {
            branch: branch.clone(),
            session_id: format!("sess-{session_seq}-{peer}"),
        };
        let upstream = upstream_addr.clone();
        let ic = Arc::clone(&interceptor);
        tokio::spawn(async move {
            if let Err(err) = handle_client(client, &upstream, ctx, ic).await {
                tracing::debug!("Proxy session ended with error: {err}");
            }
        });
    }
}

async fn handle_client(
    mut client: TcpStream,
    upstream_addr: &str,
    ctx: QueryContext,
    interceptor: Arc<dyn QueryInterceptor>,
) -> Result<(), LibError> {
    // 1. Read StartupPacket (handling SSLRequest -> 'N')
    let startup_bytes = loop {
        match read_startup_packet(&mut client).await? {
            Some(StartupPacket::SslRequest) => {
                client
                    .write_all(b"N")
                    .await
                    .map_err(|e| LibError::Proxy(format!("Failed writing SSL deny: {e}")))?;
            }
            Some(StartupPacket::StartupMessage(bytes)) => break bytes,
            None => return Ok(()),
        }
    };

    // 2. Connect upstream and forward StartupMessage
    let mut upstream = TcpStream::connect(upstream_addr).await.map_err(|e| {
        LibError::Proxy(format!("Failed connecting to upstream '{upstream_addr}': {e}"))
    })?;
    upstream
        .write_all(&startup_bytes)
        .await
        .map_err(|e| LibError::Proxy(format!("Failed forwarding StartupMessage: {e}")))?;

    // 3. Relay authentication handshake until ReadyForQuery ('Z')
    loop {
        let Some(frame) = read_pg_frame(&mut upstream).await? else {
            return Ok(());
        };
        write_pg_frame(&mut client, &frame).await?;

        if frame.tag == b'R' && frame.payload.len() >= 4 {
            let auth_type = i32::from_be_bytes([
                frame.payload[0],
                frame.payload[1],
                frame.payload[2],
                frame.payload[3],
            ]);
            // auth_type 0 = AuthenticationOk, 12 = AuthenticationSASLFinal (neither expects a client reply)
            if auth_type != 0 && auth_type != 12 {
                client
                    .flush()
                    .await
                    .map_err(|e| LibError::Proxy(format!("Flush error: {e}")))?;
                if let Some(resp) = read_pg_frame(&mut client).await? {
                    write_pg_frame(&mut upstream, &resp).await?;
                } else {
                    return Ok(());
                }
            }
        } else if frame.tag == b'Z' {
            client
                .flush()
                .await
                .map_err(|e| LibError::Proxy(format!("Flush error: {e}")))?;
            break;
        } else if frame.tag == b'E' {
            client
                .flush()
                .await
                .map_err(|e| LibError::Proxy(format!("Flush error: {e}")))?;
        }
    }

    // 4. Main Query Loop
    let mut pending_extended_sql: Option<String> = None;
    while let Some(frame) = read_pg_frame(&mut client).await? {
        match frame.tag {
            b'X' => {
                let _ = write_pg_frame(&mut upstream, &frame).await;
                let _ = upstream.flush().await;
                break;
            }
            b'Q' => {
                let raw_sql = frame.parse_c_string().unwrap_or_default().to_string();
                let intercepted = interceptor.before_query(&ctx, &raw_sql).await?;
                let rewritten = intercepted.analyzed.rewritten_sql.clone();

                write_pg_frame(&mut upstream, &PgFrame::simple_query(&rewritten)).await?;
                upstream
                    .flush()
                    .await
                    .map_err(|e| LibError::Proxy(format!("Upstream flush error: {e}")))?;

                let (mut frames, mut data_rows, mut has_error) =
                    collect_until_ready(&mut upstream).await?;

                if intercepted.analyzed.kind == QueryKind::Select && data_rows == 0 && !has_error {
                    match interceptor
                        .on_empty_select(&ctx, &intercepted.analyzed)
                        .await
                    {
                        Ok(hydration) if hydration.rows_hydrated > 0 => {
                            write_pg_frame(&mut upstream, &PgFrame::simple_query(&rewritten))
                                .await?;
                            upstream
                                .flush()
                                .await
                                .map_err(|e| LibError::Proxy(format!("Upstream flush error: {e}")))?;
                            let replayed = collect_until_ready(&mut upstream).await?;
                            frames = replayed.0;
                            data_rows = replayed.1;
                            has_error = replayed.2;
                        }
                        Ok(_) => {}
                        Err(e) => {
                            tracing::warn!("Lazy hydration failed, returning empty local result: {e}");
                        }
                    }
                }

                let status = if has_error { "error" } else { "ok" }.to_string();
                interceptor
                    .after_query(
                        &ctx,
                        &QueryExecutionRecord {
                            analyzed: intercepted.analyzed,
                            raw_sql,
                            rows_returned: data_rows,
                            status,
                        },
                    )
                    .await?;

                for resp in &frames {
                    write_pg_frame(&mut client, resp).await?;
                }
                client
                    .flush()
                    .await
                    .map_err(|e| LibError::Proxy(format!("Client flush error: {e}")))?;
            }
            other_tag => {
                if other_tag == b'P' {
                    if let Some(stmt_end) = frame.payload.iter().position(|&b| b == 0) {
                        let rest = &frame.payload[stmt_end + 1..];
                        if let Some(sql_end) = rest.iter().position(|&b| b == 0) {
                            if let Ok(sql) = std::str::from_utf8(&rest[..sql_end]) {
                                if !sql.trim().is_empty() {
                                    pending_extended_sql = Some(sql.to_string());
                                }
                            }
                        }
                    }
                }
                write_pg_frame(&mut upstream, &frame).await?;
                if other_tag == b'S' || other_tag == b'H' {
                    upstream
                        .flush()
                        .await
                        .map_err(|e| LibError::Proxy(format!("Upstream flush error: {e}")))?;
                    let (frames, data_rows, has_error) = collect_until_ready(&mut upstream).await?;
                    for resp in &frames {
                        write_pg_frame(&mut client, resp).await?;
                    }
                    client
                        .flush()
                        .await
                        .map_err(|e| LibError::Proxy(format!("Client flush error: {e}")))?;

                    if other_tag == b'S' {
                        if let Some(raw_sql) = pending_extended_sql.take() {
                            let intercepted = interceptor.before_query(&ctx, &raw_sql).await?;
                            let status = if has_error { "error" } else { "ok" }.to_string();
                            interceptor
                                .after_query(
                                    &ctx,
                                    &QueryExecutionRecord {
                                        analyzed: intercepted.analyzed,
                                        raw_sql,
                                        rows_returned: data_rows,
                                        status,
                                    },
                                )
                                .await?;
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

async fn collect_until_ready(
    upstream: &mut TcpStream,
) -> Result<(Vec<PgFrame>, usize, bool), LibError> {
    let mut frames = Vec::new();
    let mut data_rows = 0usize;
    let mut has_error = false;

    loop {
        let Some(frame) = read_pg_frame(upstream).await? else {
            return Err(LibError::Proxy(
                "Upstream PostgreSQL closed connection unexpectedly".to_string(),
            ));
        };
        if frame.tag == b'D' {
            data_rows += 1;
        } else if frame.tag == b'E' {
            has_error = true;
        }
        let is_ready = frame.tag == b'Z';
        frames.push(frame);
        if is_ready {
            break;
        }
    }

    Ok((frames, data_rows, has_error))
}
