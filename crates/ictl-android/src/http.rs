//! Just enough HTTP/1.1 to talk to the device agent: one request per connection.
//!
//! Every error says whether the request may have reached the other side. Until the last byte of
//! the request is written nothing can have been acted on ([`HttpError::NotSent`]); from then on a
//! timeout, a dropped connection or a garbled answer all leave that open ([`HttpError::Sent`]).
//! Nothing here retries: an input that may have been delivered must not be sent again.

use std::io;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::time::{Instant, timeout_at};

/// The status line and headers together stay far below this; more means it is not HTTP.
const MAX_HEAD: usize = 64 * 1024;
/// The biggest body taken: a screenshot of a large tablet in base64 is a few MB.
const MAX_BODY: usize = 64 * 1024 * 1024;
/// Longer timeouts are cut to this, so a deadline never overflows the clock.
const MAX_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

/// The moment `timeout` from now runs out, with `timeout` capped at a day.
pub(crate) fn deadline_after(timeout: Duration) -> Instant {
    Instant::now() + timeout.min(MAX_TIMEOUT)
}

/// Why a request got no answer, sorted by whether it may have been delivered.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HttpError {
    /// No connection to the other side could be opened.
    #[error("{}", ictl_l10n::trf!("无法连接：{0}", "Could not connect: {0}", .0))]
    Connect(String),
    /// The connection failed before the whole request was written: nothing was delivered.
    #[error("{}", ictl_l10n::trf!("请求未发出：{0}", "The request was not sent: {0}", .0))]
    NotSent(String),
    /// The request was written, then the answer timed out, broke off or made no sense: it may
    /// have been acted on.
    #[error("{}", ictl_l10n::trf!("请求已发出，但没有收到有效回复：{0}", "The request was sent, but no valid answer came back: {0}", .0))]
    Sent(String),
}

/// Send one request on `stream` and read the answer: the status code and the body.
///
/// `body` goes out as JSON. The request says `Connection: close`; the answer's body is read by
/// `Content-Length`, as chunks (`Transfer-Encoding: chunked`), or up to the end of the stream.
/// `timeout` bounds the whole exchange.
pub async fn request<S>(
    stream: S,
    method: &str,
    path: &str,
    body: Option<&serde_json::Value>,
    timeout: Duration,
) -> Result<(u16, Vec<u8>), HttpError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    request_until(stream, method, path, body, deadline_after(timeout), timeout).await
}

/// [`request`] against a `deadline` set by the caller, who may have spent part of `timeout`
/// before (opening the stream). Messages name `timeout`, the budget of the whole call.
pub(crate) async fn request_until<S>(
    mut stream: S,
    method: &str,
    path: &str,
    body: Option<&serde_json::Value>,
    deadline: Instant,
    timeout: Duration,
) -> Result<(u16, Vec<u8>), HttpError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let request = encode(method, path, body);

    // `timeout_at` polls its future before it looks at the clock, so a write started after the
    // deadline could still go out whole. Out of time means not writing at all.
    if Instant::now() >= deadline {
        return Err(HttpError::NotSent(ictl_l10n::trf!(
            "{0:?} 已用完，请求没有发出",
            "the {0:?} timeout ran out before the request was written",
            timeout
        )));
    }

    // Until `write_all` returns, the last byte has not left: the agent cannot have a whole
    // request, and a request it does not have in full is not acted on.
    match timeout_at(deadline, stream.write_all(&request)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(HttpError::NotSent(e.to_string())),
        Err(_) => {
            return Err(HttpError::NotSent(ictl_l10n::trf!(
                "{0:?} 内没能写完请求",
                "the request could not be written within {0:?}",
                timeout
            )));
        }
    }

    // Everything from here on happens after the request went out.
    let answer = async move {
        stream.flush().await?;
        read_response(&mut BufReader::new(stream)).await
    };
    match timeout_at(deadline, answer).await {
        Ok(Ok(answer)) => Ok(answer),
        Ok(Err(e)) => Err(HttpError::Sent(e.to_string())),
        Err(_) => Err(HttpError::Sent(ictl_l10n::trf!("{0:?} 内没有回复", "no answer within {0:?}", timeout))),
    }
}

/// The request on the wire: head and body in one buffer, so it goes out in one write.
fn encode(method: &str, path: &str, body: Option<&serde_json::Value>) -> Vec<u8> {
    let mut head =
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept: application/json\r\nConnection: close\r\n");
    let body = body.map(|b| serde_json::to_vec(b).expect("a JSON value always serializes"));
    if let Some(body) = &body {
        head.push_str(&format!("Content-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    let mut request = head.into_bytes();
    request.extend(body.unwrap_or_default());
    request
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

/// Read the status line, the headers and the body.
async fn read_response<R: AsyncBufRead + Unpin>(reader: &mut R) -> io::Result<(u16, Vec<u8>)> {
    // An agent that took the request and hung up (a zombie, or one that died) shows up here.
    if reader.fill_buf().await?.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            ictl_l10n::tr!("连接在任何回复之前就关闭了", "the connection closed before any answer"),
        ));
    }
    let mut head_len = 0;
    let status_line = read_line(reader, &mut head_len).await?;
    let status = parse_status(&status_line)?;

    let mut content_length = None;
    let mut chunked = false;
    loop {
        let line = read_line(reader, &mut head_len).await?;
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(invalid(format!("bad header line {line:?}")));
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            let len = value.parse::<usize>().map_err(|_| invalid(format!("bad Content-Length {value:?}")))?;
            content_length = Some(len);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            chunked = value.rsplit(',').next().is_some_and(|last| last.trim().eq_ignore_ascii_case("chunked"));
        }
    }

    let body = if chunked {
        read_chunked(reader).await?
    } else if let Some(len) = content_length {
        if len > MAX_BODY {
            return Err(invalid(format!("body of {len} bytes is too big")));
        }
        let mut body = vec![0u8; len];
        reader.read_exact(&mut body).await?;
        body
    } else {
        // No length: the body runs to the end of the connection, which `Connection: close` ends.
        let mut body = Vec::new();
        (&mut *reader).take(MAX_BODY as u64 + 1).read_to_end(&mut body).await?;
        if body.len() > MAX_BODY {
            return Err(invalid("body is too big"));
        }
        body
    };
    Ok((status, body))
}

/// `HTTP/1.x <3 digits> <reason>`: the status code.
fn parse_status(line: &str) -> io::Result<u16> {
    let mut parts = line.splitn(3, ' ');
    let version = parts.next().unwrap_or_default();
    let code = parts.next().unwrap_or_default();
    if !version.starts_with("HTTP/1.") || code.len() != 3 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid(format!("bad status line {line:?}")));
    }
    Ok(code.parse().expect("three digits"))
}

/// A `Transfer-Encoding: chunked` body: hex size lines (extensions ignored), each chunk followed by
/// CRLF, ended by a zero size and optional trailers up to an empty line.
async fn read_chunked<R: AsyncBufRead + Unpin>(reader: &mut R) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    let mut line_len = 0;
    loop {
        let line = read_line(reader, &mut line_len).await?;
        let size = line.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size, 16).map_err(|_| invalid(format!("bad chunk size {line:?}")))?;
        if size == 0 {
            break;
        }
        // `size` may be anything up to `usize::MAX`: compare without adding.
        if size > MAX_BODY - body.len() {
            return Err(invalid("body is too big"));
        }
        let start = body.len();
        body.resize(start + size, 0);
        reader.read_exact(&mut body[start..]).await?;
        let end = read_line(reader, &mut line_len).await?;
        if !end.is_empty() {
            return Err(invalid("chunk not followed by CRLF"));
        }
        line_len = 0;
    }
    // Trailers, up to the empty line.
    while !read_line(reader, &mut line_len).await?.is_empty() {}
    Ok(body)
}

/// One line without its CRLF (a bare LF is accepted). `total` counts the bytes read for the
/// part being read, so a peer that never ends its head cannot grow it without bound.
async fn read_line<R: AsyncBufRead + Unpin>(reader: &mut R, total: &mut usize) -> io::Result<String> {
    let mut line = Vec::new();
    let limit = MAX_HEAD.saturating_sub(*total) as u64 + 1;
    let n = (&mut *reader).take(limit).read_until(b'\n', &mut line).await?;
    *total += n;
    if *total > MAX_HEAD {
        return Err(invalid("header section is too long"));
    }
    if !line.ends_with(b"\n") {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "connection closed in the middle of the answer"));
    }
    line.pop();
    if line.ends_with(b"\r") {
        line.pop();
    }
    String::from_utf8(line).map_err(|_| invalid("header line is not UTF-8"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};

    /// Read one whole request off the server side: the head, then a `Content-Length` body.
    async fn read_request(server: &mut DuplexStream) -> (String, Vec<u8>) {
        let mut buf = Vec::new();
        let head_end = loop {
            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break i + 4;
            }
            let mut byte = [0u8; 1];
            server.read_exact(&mut byte).await.expect("request head");
            buf.push(byte[0]);
        };
        let head = String::from_utf8(buf[..head_end].to_vec()).unwrap();
        let len = head
            .lines()
            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap()))
            .unwrap_or(0usize);
        let mut body = vec![0u8; len];
        server.read_exact(&mut body).await.expect("request body");
        (head, body)
    }

    #[tokio::test]
    async fn content_length_and_chunked() {
        // Content-Length.
        let (client, mut server) = duplex(64 * 1024);
        let fake = tokio::spawn(async move {
            let (head, body) = read_request(&mut server).await;
            assert!(head.starts_with("POST /session HTTP/1.1\r\n"), "{head}");
            assert!(head.contains("\r\nConnection: close\r\n"), "{head}");
            assert!(head.contains("\r\nContent-Type: application/json"), "{head}");
            assert_eq!(serde_json::from_slice::<serde_json::Value>(&body).unwrap(), serde_json::json!({"a": 1}));
            server
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"value\":1}",
                )
                .await
                .unwrap();
        });
        let body = serde_json::json!({"a": 1});
        let (status, answer) = request(client, "POST", "/session", Some(&body), Duration::from_secs(5)).await.unwrap();
        assert_eq!(status, 200);
        assert_eq!(answer, b"{\"value\":1}");
        fake.await.unwrap();

        // Chunked, with a chunk extension and a trailer; the stream stays open after the last
        // chunk, so the end must come from the zero chunk, not from the connection closing.
        let (client, mut server) = duplex(64 * 1024);
        let fake = tokio::spawn(async move {
            let (head, body) = read_request(&mut server).await;
            assert!(head.starts_with("GET /status HTTP/1.1\r\n"), "{head}");
            assert!(!head.to_ascii_lowercase().contains("content-length"), "{head}");
            assert!(body.is_empty());
            server
                .write_all(
                    b"HTTP/1.1 500 Internal Server Error\r\ntransfer-encoding: Chunked\r\n\r\n\
                      5\r\n{\"val\r\nA;ext=1\r\nue\":\"\xc3\xa9x\"}\r\n0\r\nX-Trailer: 1\r\n\r\n",
                )
                .await
                .unwrap();
            // Keep the connection open until the client is done.
            let mut rest = Vec::new();
            server.read_to_end(&mut rest).await.unwrap();
        });
        let (status, answer) = request(client, "GET", "/status", None, Duration::from_secs(5)).await.unwrap();
        assert_eq!(status, 500);
        assert_eq!(String::from_utf8(answer).unwrap(), "{\"value\":\"éx\"}");
        fake.await.unwrap();
    }

    #[tokio::test]
    async fn body_without_length_runs_to_the_end_of_the_stream() {
        let (client, mut server) = duplex(64 * 1024);
        let fake = tokio::spawn(async move {
            read_request(&mut server).await;
            server.write_all(b"HTTP/1.0 200 OK\r\n\r\n{\"value\":null}").await.unwrap();
        });
        let (status, answer) = request(client, "GET", "/x", None, Duration::from_secs(5)).await.unwrap();
        assert_eq!((status, answer.as_slice()), (200, &b"{\"value\":null}"[..]));
        fake.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn timeout_after_write_is_sent() {
        let (client, mut server) = duplex(64 * 1024);
        let fake = tokio::spawn(async move {
            read_request(&mut server).await;
            // Silent from here on; hold the stream open past the client's timeout.
            tokio::time::sleep(Duration::from_secs(60)).await;
            drop(server);
        });
        let body = serde_json::json!({"actions": []});
        let err = request(client, "POST", "/session/s/actions", Some(&body), Duration::from_secs(2)).await.unwrap_err();
        assert!(matches!(err, HttpError::Sent(_)), "{err:?}");
        fake.abort();
    }

    #[tokio::test]
    async fn closed_after_write_is_sent() {
        let (client, mut server) = duplex(64 * 1024);
        let fake = tokio::spawn(async move {
            read_request(&mut server).await;
            // Half an answer, then hang up.
            server.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\n{\"va").await.unwrap();
        });
        let err = request(client, "GET", "/x", None, Duration::from_secs(5)).await.unwrap_err();
        assert!(matches!(err, HttpError::Sent(_)), "{err:?}");
        fake.await.unwrap();

        // Took the whole request and hung up without a byte: what a dying agent does.
        let (client, mut server) = duplex(64 * 1024);
        let fake = tokio::spawn(async move {
            read_request(&mut server).await;
        });
        let err = request(client, "GET", "/x", None, Duration::from_secs(5)).await.unwrap_err();
        let HttpError::Sent(message) = &err else { panic!("{err:?}") };
        assert!(
            message.contains("closed before any answer") || message.contains("连接在任何回复之前就关闭了"),
            "{message}"
        );
        fake.await.unwrap();
    }

    #[tokio::test]
    async fn bad_chunk_sizes_are_sent() {
        let answers: [&[u8]; 4] = [
            // Adding this size to the 1 byte already read overflows `usize`.
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nA\r\nffffffffffffffff\r\nxyz",
            // One byte over the body limit.
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4000001\r\nxyz",
            // Too many digits for `usize`.
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1ffffffffffffffff\r\nxyz",
            // Not hex.
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\nxyz",
        ];
        for answer in answers {
            let (client, mut server) = duplex(64 * 1024);
            let fake = tokio::spawn(async move {
                read_request(&mut server).await;
                server.write_all(answer).await.unwrap();
            });
            let err = request(client, "GET", "/x", None, Duration::from_secs(5)).await.unwrap_err();
            assert!(matches!(err, HttpError::Sent(_)), "{:?}: {err:?}", String::from_utf8_lossy(answer));
            fake.await.unwrap();
        }
    }

    #[tokio::test]
    async fn no_budget_left_writes_nothing() {
        let (client, mut server) = duplex(64 * 1024);
        let body = serde_json::json!({"actions": []});
        let err = request(client, "POST", "/session/s/actions", Some(&body), Duration::ZERO).await.unwrap_err();
        assert!(matches!(err, HttpError::NotSent(_)), "{err:?}");
        // The client is gone; not one byte of the request reached the other side.
        let mut seen = Vec::new();
        server.read_to_end(&mut seen).await.unwrap();
        assert!(seen.is_empty(), "{:?}", String::from_utf8_lossy(&seen));
    }

    #[tokio::test]
    async fn huge_timeout_is_capped() {
        let (client, mut server) = duplex(64 * 1024);
        let fake = tokio::spawn(async move {
            read_request(&mut server).await;
            server.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}").await.unwrap();
        });
        let (status, _) = request(client, "GET", "/x", None, Duration::MAX).await.unwrap();
        assert_eq!(status, 200);
        fake.await.unwrap();
    }

    #[tokio::test]
    async fn garbled_answer_is_sent() {
        for answer in
            [&b"SSH-2.0-hello\r\n\r\n"[..], b"HTTP/1.1 abc OK\r\n\r\n", b"HTTP/1.1 200 OK\r\nContent-Length: x\r\n\r\n"]
        {
            let (client, mut server) = duplex(64 * 1024);
            let fake = tokio::spawn(async move {
                read_request(&mut server).await;
                server.write_all(answer).await.unwrap();
            });
            let err = request(client, "GET", "/x", None, Duration::from_secs(5)).await.unwrap_err();
            assert!(matches!(err, HttpError::Sent(_)), "{answer:?}: {err:?}");
            fake.await.unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn timeout_while_writing_is_not_sent() {
        // A 16-byte pipe that nobody reads: the request never fits, so it is never complete.
        let (client, server) = duplex(16);
        let body = serde_json::json!({"actions": []});
        let err = request(client, "POST", "/session/s/actions", Some(&body), Duration::from_secs(2)).await.unwrap_err();
        assert!(matches!(err, HttpError::NotSent(_)), "{err:?}");
        drop(server);
    }

    #[tokio::test]
    async fn closed_before_the_request_is_written_is_not_sent() {
        let (client, server) = duplex(16);
        drop(server);
        let err = request(client, "GET", "/status", None, Duration::from_secs(5)).await.unwrap_err();
        assert!(matches!(err, HttpError::NotSent(_)), "{err:?}");
    }
}
