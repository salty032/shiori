use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::db::ShioriDb;
use crate::system::settings::SettingsStore;

const SOCKET_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_HTTP_HEADERS: usize = 64;
const MEDIA_WORKER_THREADS: usize = 8;
const BASE_CACHE_TTL: Duration = Duration::from_secs(5);

struct CanonicalBaseCache {
    key: (Option<String>, Vec<String>),
    canonical_bases: Vec<PathBuf>,
    refreshed_at: Instant,
}

impl CanonicalBaseCache {
    fn get_or_refresh(
        cache: &Mutex<Option<Self>>,
        db: &ShioriDb,
        settings: &SettingsStore,
    ) -> Vec<PathBuf> {
        let st = settings.get();
        let key = (st.capture_root.clone(), st.previous_capture_roots.clone());
        if let Ok(guard) = cache.lock() {
            if let Some(ref entry) = *guard {
                if entry.key == key && entry.refreshed_at.elapsed() < BASE_CACHE_TTL {
                    return entry.canonical_bases.clone();
                }
            }
        }
        let bases = db.paths.allowed_media_bases(&st);
        let canonical = db.paths.canonicalize_allowed_bases(&bases);
        if let Ok(mut guard) = cache.lock() {
            *guard = Some(Self {
                key,
                canonical_bases: canonical.clone(),
                refreshed_at: Instant::now(),
            });
        }
        canonical
    }
}

fn is_allowed_media_origin(origin: &str) -> bool {
    matches!(
        origin,
        "http://tauri.localhost"
            | "https://tauri.localhost"
            | "tauri://localhost"
            | "http://127.0.0.1:1420"
            | "http://localhost:1420"
    )
}

pub fn guess_mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("mp4") | Some("m4v") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mkv") => "video/x-matroska",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        _ => "application/octet-stream",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteRangeParse {
    Valid(u64, u64),
    Unsatisfiable,
    Malformed,
}

pub fn parse_byte_range(range_header: &str, total_len: u64) -> ByteRangeParse {
    let Some(spec) = range_header.strip_prefix("bytes=") else {
        return ByteRangeParse::Malformed;
    };
    let Some(first_range) = spec.split(',').next().map(str::trim) else {
        return ByteRangeParse::Malformed;
    };
    let Some((start_str, end_str)) = first_range.split_once('-') else {
        return ByteRangeParse::Malformed;
    };

    if start_str.is_empty() {
        let Ok(suffix) = end_str.parse::<u64>() else {
            return ByteRangeParse::Malformed;
        };
        if suffix == 0 || total_len == 0 {
            return ByteRangeParse::Unsatisfiable;
        }
        let start = total_len.saturating_sub(suffix);
        return ByteRangeParse::Valid(start, total_len - 1);
    }

    let Ok(start) = start_str.parse::<u64>() else {
        return ByteRangeParse::Malformed;
    };
    let parsed_end = if end_str.is_empty() {
        None
    } else {
        match end_str.parse::<u64>() {
            Ok(v) => Some(v),
            Err(_) => return ByteRangeParse::Malformed,
        }
    };
    if total_len == 0 || start >= total_len {
        return ByteRangeParse::Unsatisfiable;
    }
    let end = parsed_end.map_or(total_len - 1, |e| e.min(total_len - 1));
    if end < start {
        return ByteRangeParse::Unsatisfiable;
    }
    ByteRangeParse::Valid(start, end)
}

/// Spawns the single-boundary local HTTP Range (206) server for Shiori media on a bounded
/// worker thread pool (avoiding unbounded thread creation during rapid thumbnail scrolling).
/// Only accepts `/capfile?id=<id>&kind=<media|thumb>` resolved strictly via DB + allowed bases.
pub fn spawn_local_media_server(db: ShioriDb, settings: SettingsStore) -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("Failed to bind local media server: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("Failed to get media server port: {e}"))?
        .port();

    let (tx, rx) = mpsc::channel::<TcpStream>();
    let rx = Arc::new(Mutex::new(rx));
    let base_cache: Arc<Mutex<Option<CanonicalBaseCache>>> = Arc::new(Mutex::new(None));

    for i in 0..MEDIA_WORKER_THREADS {
        let rx_w = rx.clone();
        let db_w = db.clone();
        let settings_w = settings.clone();
        let cache_w = base_cache.clone();
        let _ = thread::Builder::new()
            .name(format!("shiori-media-{i}"))
            .spawn(move || loop {
                let stream = {
                    let Ok(guard) = rx_w.lock() else {
                        break;
                    };
                    match guard.recv() {
                        Ok(s) => s,
                        Err(_) => break,
                    }
                };
                let _ = handle_http_client(stream, &db_w, &settings_w, &cache_w);
            });
    }

    let _ = thread::Builder::new()
        .name("shiori-media-accept".to_string())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                if tx.send(stream).is_err() {
                    break;
                }
            }
        });

    Ok(port)
}

fn parse_query_params(query: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            map.insert(k.to_string(), v.to_string());
        }
    }
    map
}

fn handle_http_client(
    mut stream: TcpStream,
    db: &ShioriDb,
    settings: &SettingsStore,
    base_cache: &Mutex<Option<CanonicalBaseCache>>,
) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(SOCKET_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SOCKET_TIMEOUT));
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Ok(());
    }
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        return Ok(());
    }
    let method = parts[0];
    let raw_target = parts[1];
    let (target, query_str) = match raw_target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (raw_target, ""),
    };

    let mut range_header: Option<String> = None;
    let mut origin_header: Option<String> = None;
    for _ in 0..MAX_HTTP_HEADERS {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("range") {
                range_header = Some(v.trim().to_string());
            } else if k.eq_ignore_ascii_case("origin") {
                origin_header = Some(v.trim().to_string());
            }
        }
    }

    if !(method.eq_ignore_ascii_case("GET") || method.eq_ignore_ascii_case("HEAD")) {
        stream.write_all(
            b"HTTP/1.1 405 Method Not Allowed\r\nAllow: GET, HEAD\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )?;
        return Ok(());
    }

    let resolved_path = if target == "/capfile" {
        let q = parse_query_params(query_str);
        let id = q
            .get("id")
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|&v| v > 0);
        let kind = q.get("kind").map(String::as_str).unwrap_or("media");
        id.and_then(|image_id| {
            let canonical_bases = CanonicalBaseCache::get_or_refresh(base_cache, db, settings);
            db.resolve_media_path_canonical(image_id, kind, &canonical_bases)
        })
    } else {
        None
    };

    let Some(path) = resolved_path else {
        stream.write_all(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )?;
        return Ok(());
    };

    let mut file = match File::open(&path) {
        Ok(f) => f,
        Err(_) => {
            stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )?;
            return Ok(());
        }
    };
    let total = file.metadata()?.len();
    let mime = guess_mime(&path);

    let (status_line, start, end) = if let Some(ref rh) = range_header {
        match parse_byte_range(rh, total) {
            ByteRangeParse::Valid(s, e) => ("HTTP/1.1 206 Partial Content", s, e),
            ByteRangeParse::Malformed => ("HTTP/1.1 200 OK", 0, total.saturating_sub(1)),
            ByteRangeParse::Unsatisfiable => {
                let hdr = format!(
                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                stream.write_all(hdr.as_bytes())?;
                return Ok(());
            }
        }
    } else {
        ("HTTP/1.1 200 OK", 0, total.saturating_sub(1))
    };

    let content_len = if total == 0 { 0 } else { end - start + 1 };
    let mut headers = format!(
        "{status_line}\r\nContent-Type: {mime}\r\nAccept-Ranges: bytes\r\nCache-Control: private, max-age=3600\r\nContent-Length: {content_len}\r\nConnection: close\r\n"
    );
    if let Some(ref origin) = origin_header {
        if is_allowed_media_origin(origin) {
            headers.push_str(&format!(
                "Access-Control-Allow-Origin: {origin}\r\nVary: Origin\r\n"
            ));
        }
    }
    if status_line.contains("206") {
        headers.push_str(&format!("Content-Range: bytes {start}-{end}/{total}\r\n"));
    }
    headers.push_str("\r\n");
    stream.write_all(headers.as_bytes())?;

    if method.eq_ignore_ascii_case("HEAD") || content_len == 0 {
        return Ok(());
    }

    file.seek(SeekFrom::Start(start))?;
    let mut remaining = content_len;
    let mut buf = [0u8; 64 * 1024];
    while remaining > 0 {
        let to_read = (remaining as usize).min(buf.len());
        let n = file.read(&mut buf[..to_read])?;
        if n == 0 {
            break;
        }
        stream.write_all(&buf[..n])?;
        remaining -= n as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_and_suffix_byte_ranges() {
        assert_eq!(parse_byte_range("bytes=0-99", 1000), ByteRangeParse::Valid(0, 99));
        assert_eq!(parse_byte_range("bytes=500-", 1000), ByteRangeParse::Valid(500, 999));
        assert_eq!(parse_byte_range("bytes=-200", 1000), ByteRangeParse::Valid(800, 999));
        assert_eq!(parse_byte_range("bytes=1000-", 1000), ByteRangeParse::Unsatisfiable);
        assert_eq!(parse_byte_range("bytes=500-400", 1000), ByteRangeParse::Unsatisfiable);
        assert_eq!(parse_byte_range("items=0-5", 1000), ByteRangeParse::Malformed);
        assert_eq!(parse_byte_range("bytes=abc-def", 1000), ByteRangeParse::Malformed);
    }
}
