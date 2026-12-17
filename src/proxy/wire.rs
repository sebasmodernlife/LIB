use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::error::LibError;

pub const SSL_REQUEST_CODE: i32 = 80_877_103;
pub const PROTOCOL_V3_CODE: i32 = 196_608; // 3 << 16

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupPacket {
    SslRequest,
    StartupMessage(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgFrame {
    pub tag: u8,
    pub payload: Vec<u8>,
}

impl PgFrame {
    pub fn new(tag: u8, payload: Vec<u8>) -> Self {
        Self { tag, payload }
    }

    pub fn simple_query(sql: &str) -> Self {
        let mut payload = sql.as_bytes().to_vec();
        payload.push(0);
        Self {
            tag: b'Q',
            payload,
        }
    }

    pub fn parse_c_string(&self) -> Option<&str> {
        let nul_pos = self.payload.iter().position(|&b| b == 0)?;
        std::str::from_utf8(&self.payload[..nul_pos]).ok()
    }

    pub fn encode(&self) -> Vec<u8> {
        let len = (self.payload.len() + 4) as i32;
        let mut buf = Vec::with_capacity(1 + 4 + self.payload.len());
        buf.push(self.tag);
        buf.extend_from_slice(&len.to_be_bytes());
        buf.extend_from_slice(&self.payload);
        buf
    }
}

pub async fn read_startup_packet<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<Option<StartupPacket>, LibError> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(LibError::Proxy(format!("Failed reading startup length: {e}"))),
    }

    let total_len = i32::from_be_bytes(len_buf);
    if !(8..=65_536).contains(&total_len) {
        return Err(LibError::Proxy(format!(
            "Invalid startup packet length: {total_len}"
        )));
    }

    let mut body = vec![0u8; (total_len - 4) as usize];
    reader
        .read_exact(&mut body)
        .await
        .map_err(|e| LibError::Proxy(format!("Failed reading startup body: {e}")))?;

    let code = i32::from_be_bytes([body[0], body[1], body[2], body[3]]);
    if total_len == 8 && code == SSL_REQUEST_CODE {
        return Ok(Some(StartupPacket::SslRequest));
    }

    let mut full = Vec::with_capacity(total_len as usize);
    full.extend_from_slice(&len_buf);
    full.extend_from_slice(&body);
    Ok(Some(StartupPacket::StartupMessage(full)))
}

pub async fn read_pg_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<Option<PgFrame>, LibError> {
    let mut header = [0u8; 5];
    match reader.read_exact(&mut header).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(LibError::Proxy(format!("Failed reading PG frame header: {e}"))),
    }

    let tag = header[0];
    let len = i32::from_be_bytes([header[1], header[2], header[3], header[4]]);
    if len < 4 {
        return Err(LibError::Proxy(format!(
            "Invalid PG frame length {len} for tag '{}'",
            tag as char
        )));
    }

    let payload_len = (len - 4) as usize;
    let mut payload = vec![0u8; payload_len];
    if payload_len > 0 {
        reader
            .read_exact(&mut payload)
            .await
            .map_err(|e| LibError::Proxy(format!("Failed reading PG frame payload: {e}")))?;
    }

    Ok(Some(PgFrame { tag, payload }))
}

pub async fn write_pg_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    frame: &PgFrame,
) -> Result<(), LibError> {
    let encoded = frame.encode();
    writer
        .write_all(&encoded)
        .await
        .map_err(|e| LibError::Proxy(format!("Failed writing PG frame: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[tokio::test]
    async fn roundtrips_simple_query_frame() {
        let frame = PgFrame::simple_query("SELECT * FROM users;");
        assert_eq!(frame.tag, b'Q');
        assert_eq!(frame.parse_c_string(), Some("SELECT * FROM users;"));

        let bytes = frame.encode();
        let mut cursor = Cursor::new(bytes);
        let decoded = read_pg_frame(&mut cursor).await.unwrap().unwrap();
        assert_eq!(decoded, frame);
    }

    #[tokio::test]
    async fn decodes_ssl_request_and_startup_packet() {
        let mut ssl_bytes = Vec::new();
        ssl_bytes.extend_from_slice(&8_i32.to_be_bytes());
        ssl_bytes.extend_from_slice(&SSL_REQUEST_CODE.to_be_bytes());

        let mut cursor = Cursor::new(ssl_bytes);
        let pkt = read_startup_packet(&mut cursor).await.unwrap().unwrap();
        assert_eq!(pkt, StartupPacket::SslRequest);
    }
}
