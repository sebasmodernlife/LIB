use thiserror::Error;

#[derive(Debug, Error)]
pub enum LibError {
    #[error("Configuration error: {0}")]
    Config(String),

    #[error("Container runtime error: {0}")]
    Runtime(String),

    #[error("State store error: {0}")]
    Store(String),

    #[error("Database error: {0}")]
    Database(String),

    #[error("SQL analysis error: {0}")]
    SqlAnalysis(String),

    #[error("Proxy error: {0}")]
    Proxy(String),

    #[error("Not implemented yet: {0}")]
    NotImplemented(&'static str),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}
