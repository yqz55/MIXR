//! Exactly one bounded HTTP/1 message per mTLS or Unix stream.
//! No proxying, redirects, chunk extensions or persistent requests.
use anyhow::{Context, Result, bail, ensure};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

async fn header(s: &mut (impl AsyncRead + Unpin)) -> Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(512);
    for _ in 0..8192 {
        buf.push(s.read_u8().await?);
        if buf.ends_with(b"\r\n\r\n") {
            return Ok(buf);
        }
    }
    bail!("header too large")
}
async fn body(
    s: &mut (impl AsyncRead + Unpin),
    headers: &[httparse::Header<'_>],
    max: usize,
) -> Result<Vec<u8>> {
    let mut length = None;
    for h in headers {
        ensure!(
            !h.name.eq_ignore_ascii_case("transfer-encoding"),
            "unsupported transfer encoding"
        );
        if h.name.eq_ignore_ascii_case("content-length") {
            ensure!(
                length.is_none() && h.value.iter().all(u8::is_ascii_digit),
                "bad length"
            );
            length = Some(std::str::from_utf8(h.value)?.parse::<usize>()?);
        }
    }
    let len = length.unwrap_or(0);
    ensure!(len <= max, "body too large");
    let mut b = vec![0; len];
    s.read_exact(&mut b).await?;
    Ok(b)
}
pub async fn read(
    s: &mut (impl AsyncRead + Unpin),
    max: usize,
) -> Result<(String, String, Vec<u8>)> {
    let head = header(s).await?;
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut q = httparse::Request::new(&mut headers);
    ensure!(q.parse(&head)?.is_complete(), "incomplete request");
    let bytes = body(s, q.headers, max).await?;
    Ok((
        q.method.context("method")?.into(),
        q.path.context("path")?.into(),
        bytes,
    ))
}
pub async fn reply(s: &mut (impl AsyncWrite + Unpin), code: u16, bytes: &[u8]) -> Result<()> {
    let text = match code {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        422 => "Unprocessable Content",
        _ => "Service Unavailable",
    };
    s.write_all(format!("HTTP/1.1 {code} {text}\r\nContent-Length: {}\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",bytes.len()).as_bytes()).await?;
    s.write_all(bytes).await?;
    s.shutdown().await?;
    Ok(())
}
pub async fn post(
    s: &mut (impl AsyncRead + AsyncWrite + Unpin),
    host: &str,
    path: &str,
    data: &[u8],
    max: usize,
) -> Result<(u16, Vec<u8>)> {
    s.write_all(format!("POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n",data.len()).as_bytes()).await?;
    s.write_all(data).await?;
    s.flush().await?;
    let head = header(s).await?;
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut response = httparse::Response::new(&mut headers);
    ensure!(response.parse(&head)?.is_complete(), "incomplete response");
    let bytes = body(s, response.headers, max).await?;
    Ok((response.code.context("status")?, bytes))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_ambiguous_length() {
        let mut req =
            b"POST /v1/join HTTP/1.1\r\nContent-Length: 4\r\nContent-Length: 5\r\n\r\n12345"
                .as_slice();
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        assert!(rt.block_on(read(&mut req, 4096)).is_err());
    }
}
