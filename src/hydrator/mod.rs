pub mod fk_resolver;
pub mod preseed;
pub mod schema;

pub use fk_resolver::{hydrate_query_with_fk, load_fk_graph, ForeignKeyEdge, ForeignKeyGraph};
pub use preseed::{preseed_tables, PreseedReport};
pub use schema::{sync_schema, SchemaSyncReport};

#[derive(Debug, Clone, Default)]
pub struct HydrationResult {
    pub rows_hydrated: usize,
    pub tables_touched: Vec<String>,
}
