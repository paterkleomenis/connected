//! Localhost HTTP range proxy for remote media.
//!
//! Downloading a multi-gigabyte video before opening it is a bad experience.
//! External players can stream over HTTP and seek with `Range` requests, so we
//! expose a tokenised `http://127.0.0.1:<port>/<token>/stream.<ext>` URL and
//! translate each range request into ranged reads over the Connected QUIC
//! filesystem protocol.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use connected_core::client::ConnectedClient;
use once_cell::sync::Lazy;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone)]
struct StreamEntry {
    ip: IpAddr,
    port: u16,
    remote_path: String,
    filename: String,
    size: u64,
    mime: String,
    created: Instant,
}

static ENTRIES: Lazy<Mutex<HashMap<String, StreamEntry>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));
static CLIENT: Lazy<Mutex<Option<Arc<ConnectedClient>>>> = Lazy::new(|| Mutex::new(None));
static STREAM_LIMIT: Lazy<tokio::sync::Semaphore> = Lazy::new(|| tokio::sync::Semaphore::new(4));
static PORT: OnceLock<Option<u16>> = OnceLock::new();

/// Register a remote file and return a localhost URL that streams it.
pub fn publish(
    client: Arc<ConnectedClient>,
    ip: IpAddr,
    port: u16,
    remote_path: String,
    filename: String,
    size: u64,
) -> Option<String> {
    let local_port = ensure_started()?;
    *CLIENT.lock().unwrap_or_else(|error| error.into_inner()) = Some(client);

    let token = uuid::Uuid::new_v4().to_string();
    let extension = std::path::Path::new(&filename)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| format!(".{extension}"))
        .unwrap_or_default();
    let mime = mime_guess::from_path(&filename)
        .first_or_octet_stream()
        .to_string();

    let mut entries = ENTRIES.lock().unwrap_or_else(|error| error.into_inner());
    entries.retain(|_, entry| entry.created.elapsed() < Duration::from_secs(12 * 60 * 60));
    entries.insert(
        token.clone(),
        StreamEntry {
            ip,
            port,
            remote_path,
            filename,
            size,
            mime,
            created: Instant::now(),
        },
    );

    Some(format!(
        "http://127.0.0.1:{local_port}/{token}/stream{extension}"
    ))
}

fn ensure_started() -> Option<u16> {
    *PORT.get_or_init(|| {
        let std_listener = std::net::TcpListener::bind(("127.0.0.1", 0)).ok()?;
        std_listener.set_nonblocking(true).ok()?;
        let port = std_listener.local_addr().ok()?.port();
        let listener = TcpListener::from_std(std_listener).ok()?;

        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(handle_connection(socket));
            }
        });

        Some(port)
    })
}

async fn handle_connection(mut socket: TcpStream) {
    let mut request = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        match socket.read(&mut buffer).await {
            Ok(0) => return,
            Ok(read) => request.extend_from_slice(&buffer[..read]),
            Err(_) => return,
        }
        if request.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
        if request.len() > 64 * 1024 {
            return;
        }
    }

    let request = String::from_utf8_lossy(&request);
    let mut lines = request.split("\r\n");
    let mut request_line = lines.next().unwrap_or_default().split_whitespace();
    let method = request_line.next().unwrap_or_default();
    let target = request_line.next().unwrap_or_default();
    if method != "GET" && method != "HEAD" {
        let _ = socket
            .write_all(b"HTTP/1.1 405 Method Not Allowed\r\nConnection: close\r\n\r\n")
            .await;
        return;
    }

    let token = target
        .trim_start_matches('/')
        .split('/')
        .next()
        .unwrap_or_default();
    let entry = ENTRIES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(token)
        .cloned();
    let Some(entry) = entry else {
        let _ = socket
            .write_all(b"HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n")
            .await;
        return;
    };

    let range_header = lines.find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("range")
            .then(|| value.trim().to_string())
    });
    let (start, end, partial) = parse_range(range_header.as_deref(), entry.size);
    let length = end.saturating_sub(start).saturating_add(1);

    let status = if partial {
        "206 Partial Content"
    } else {
        "200 OK"
    };
    let content_range = if partial {
        format!("Content-Range: bytes {start}-{end}/{}\r\n", entry.size)
    } else {
        String::new()
    };
    let disposition = sanitize_header_value(&entry.filename);
    let headers = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: {}\r\n\
         Accept-Ranges: bytes\r\n\
         Content-Length: {length}\r\n\
         {content_range}\
         Content-Disposition: inline; filename=\"{disposition}\"\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n\r\n",
        entry.mime
    );
    if socket.write_all(headers.as_bytes()).await.is_err() {
        return;
    }
    if method == "HEAD" || entry.size == 0 {
        let _ = socket.shutdown().await;
        return;
    }

    let Some(client) = CLIENT
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
    else {
        return;
    };
    let Ok(_permit) = STREAM_LIMIT.acquire().await else {
        return;
    };
    let _ = client
        .fs_stream_range(
            entry.ip,
            entry.port,
            entry.remote_path,
            start,
            length,
            &mut socket,
        )
        .await;
    let _ = socket.shutdown().await;
}

fn parse_range(header: Option<&str>, total: u64) -> (u64, u64, bool) {
    let Some(header) = header else {
        return (0, total.saturating_sub(1), false);
    };
    let Some(spec) = header.trim().strip_prefix("bytes=") else {
        return (0, total.saturating_sub(1), false);
    };
    let spec = spec.split(',').next().unwrap_or_default().trim();
    let Some((start, end)) = spec.split_once('-') else {
        return (0, total.saturating_sub(1), false);
    };

    if total == 0 {
        return (0, 0, true);
    }

    if start.is_empty() {
        let suffix = end.parse::<u64>().unwrap_or(total).min(total);
        return (total - suffix, total - 1, true);
    }

    let start = start.parse::<u64>().unwrap_or(0).min(total - 1);
    let end = if end.is_empty() {
        total - 1
    } else {
        end.parse::<u64>().unwrap_or(total - 1).min(total - 1)
    };
    (start, end.max(start), true)
}

fn sanitize_header_value(value: &str) -> String {
    value
        .chars()
        .filter(|character| !character.is_control() && *character != '"')
        .take(200)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::parse_range;

    #[test]
    fn full_range_without_header() {
        assert_eq!(parse_range(None, 100), (0, 99, false));
    }

    #[test]
    fn open_ended_range() {
        assert_eq!(parse_range(Some("bytes=10-"), 100), (10, 99, true));
    }

    #[test]
    fn closed_range_is_clamped() {
        assert_eq!(parse_range(Some("bytes=10-1000"), 100), (10, 99, true));
    }

    #[test]
    fn suffix_range() {
        assert_eq!(parse_range(Some("bytes=-10"), 100), (90, 99, true));
    }
}
