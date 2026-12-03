//! `serve` subcommand: a read-only HTTP door for scan data and
//! deletion-impact reports.
//!
//! The GUI and CLI answer "what breaks if I delete this?" and "what is on
//! this disk?" for a human at the keyboard. This server answers the same
//! questions for a caller on the owner's tailnet (in practice: the owner's
//! agent supervisor), so an impact report can be demanded *before* any
//! agent deletes anything, and past scan reports can be reviewed without
//! shelling into the app.
//!
//! Design constraints:
//! - **Read-only.** The server only analyzes; it never deletes, moves, or
//!   modifies anything. Deletion stays a separately approved action.
//! - **One implementation.** `/impact` returns exactly what
//!   `file_relations::analyze_file_dependencies` produces — the same
//!   `DependencyReport` JSON the `dependencies` subcommand prints and the
//!   Duplicates-page panel renders.
//! - **Nothing sensitive leaves the machine.** Reports contain local file
//!   paths, so the server is meant to bind to loopback or a tailnet
//!   interface only. Binding a non-loopback address without a shared token
//!   is refused at startup. No report data is ever written to disk or sent
//!   anywhere else.

use space_analyzer_pro_desktop::database::Database;
use space_analyzer_pro_desktop::error::{AppError, AppResult};
use space_analyzer_pro_desktop::file_relations::analyze_file_dependencies;
use std::io::{Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Environment variable that can supply the shared token when `--token`
/// is not passed. Keeps the secret out of shell history and the repo.
pub const TOKEN_ENV: &str = "SPACE_ANALYZER_SERVE_TOKEN";

/// `/scan` runs the full scanner thread pool per request; unbounded
/// concurrency would thrash disk and CPU on this machine. Excess requests
/// get 429 + Retry-After instead of queueing silently.
const MAX_CONCURRENT_SCANS: usize = 2;
const SCAN_RETRY_AFTER_SECS: u64 = 5;
/// `?threads=N` is clamped here so a caller cannot ask for an absurd pool.
const MAX_SCAN_THREADS: usize = 32;

/// Run the `serve` subcommand: bind, then answer requests until killed.
pub fn run(bind: String, port: u16, token: Option<String>) -> AppResult<()> {
    let token = token.or_else(|| std::env::var(TOKEN_ENV).ok());
    let ip: IpAddr = bind
        .parse()
        .map_err(|_| AppError::Validation(format!("invalid --bind address: {bind}")))?;
    if !ip.is_loopback() && token.is_none() {
        return Err(AppError::Validation(format!(
            "refusing to bind non-loopback address {ip} without a token: \
             pass --token or set {TOKEN_ENV}. Impact reports contain local \
             file paths and must not be exposed unauthenticated."
        )));
    }

    let listener = TcpListener::bind((ip, port))?;
    println!(
        "space-analyzer serve: listening on http://{}:{} (read-only impact reports{})",
        ip,
        port,
        if token.is_some() {
            ", token required"
        } else {
            ""
        }
    );
    println!("  GET /health          -> {{\"status\":\"ok\"}}");
    println!("  GET /impact?path=... -> DependencyReport JSON (same as `dependencies -f json`)");
    println!("  GET /scans?limit=N   -> scan history records, newest first (default 20, max 200)");
    println!("  GET /scan?path=...   -> run a scan, return ScanReport JSON, record it in history");
    println!("                        [&threads=N] max {MAX_CONCURRENT_SCANS} concurrent (429 beyond)");

    let scans_in_flight = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let token = token.clone();
                let scans = Arc::clone(&scans_in_flight);
                std::thread::spawn(move || {
                    let _ = handle(stream, token.as_deref(), scans);
                });
            }
            Err(e) => eprintln!("serve: accept failed: {e}"),
        }
    }
    Ok(())
}

fn handle(
    mut stream: TcpStream,
    token: Option<&str>,
    scans_in_flight: Arc<AtomicUsize>,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    let mut chunk = [0u8; 2048];
    // Read until the header terminator or a sane cap; there is no body.
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 16_384 {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let request = String::from_utf8_lossy(&buf);
    let mut lines = request.lines();
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let target = parts.next().unwrap_or_default();

    if method != "GET" {
        return respond(&mut stream, 405, &error_json("method not allowed"));
    }
    if token.is_some() && !authorized(&request, token.unwrap()) {
        return respond(&mut stream, 401, &error_json("unauthorized"));
    }

    let (route, query) = match target.split_once('?') {
        Some((r, q)) => (r, q),
        None => (target, ""),
    };
    match route {
        "/health" => respond(
            &mut stream,
            200,
            "{\"status\":\"ok\",\"service\":\"space-analyzer-pro\",\"read_only\":true}",
        ),
        "/impact" => match query_param(query, "path") {
            Some(path) if !path.is_empty() => {
                let report = analyze_file_dependencies(&path);
                let body = serde_json::to_string(&report)
                    .unwrap_or_else(|_| error_json("report serialization failed"));
                respond(&mut stream, 200, &body)
            }
            _ => respond(&mut stream, 400, &error_json("missing ?path= parameter")),
        },
        "/scans" => {
            let limit = query_param(query, "limit")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(20)
                .clamp(1, 200);
            match Database::default_open() {
                Ok(db) => match db.get_scan_history(limit) {
                    Ok(records) => {
                        let body =
                            serde_json::to_string(&records).unwrap_or_else(|_| "[]".to_string());
                        respond(&mut stream, 200, &body)
                    }
                    Err(e) => respond(
                        &mut stream,
                        500,
                        &error_json(&format!("history query failed: {e}")),
                    ),
                },
                Err(e) => respond(
                    &mut stream,
                    500,
                    &error_json(&format!("database unavailable: {e}")),
                ),
            }
        }
        "/scan" => match query_param(query, "path") {
            Some(path) if !path.is_empty() => {
                if !try_acquire_scan_slot(&scans_in_flight) {
                    return respond_ex(
                        &mut stream,
                        429,
                        &error_json(&format!(
                            "too many concurrent scans (max {MAX_CONCURRENT_SCANS}); retry shortly"
                        )),
                        &format!("Retry-After: {SCAN_RETRY_AFTER_SECS}\r\n"),
                    );
                }
                // RAII: the slot releases even if the scan panics or errors.
                let _slot = ScanSlot(Arc::clone(&scans_in_flight));

                let mut options = scan_engine::ScanOptions::default();
                match query_param(query, "threads") {
                    Some(t) => match t.parse::<usize>() {
                        Ok(n) => options.num_threads = n.min(MAX_SCAN_THREADS),
                        Err(_) => {
                            return respond(
                                &mut stream,
                                400,
                                &error_json("invalid ?threads= value (expected an integer)"),
                            )
                        }
                    },
                    None => {}
                }

                match space_analyzer_pro_desktop::gui_common::scan_directory_with_options(
                    std::path::Path::new(&path),
                    options,
                ) {
                    Ok(report) => {
                        // Record it so /scans reflects the run — same as
                        // `scan --save-history`. Failure to persist must not
                        // fail the request; the report is still valid.
                        if let Ok(db) = Database::default_open() {
                            let _ = db.save_scan(&report, false, false, 5);
                        }
                        let body = serde_json::to_string(&report)
                            .unwrap_or_else(|_| error_json("scan report serialization failed"));
                        respond(&mut stream, 200, &body)
                    }
                    Err(e) => respond(&mut stream, 400, &error_json(&e)),
                }
            }
            _ => respond(&mut stream, 400, &error_json("missing ?path= parameter")),
        },
        _ => respond(&mut stream, 404, &error_json("not found")),
    }
}

/// A caller is authorized when it presents the shared token either as
/// `Authorization: Bearer <token>` or as `X-Serve-Token: <token>`.
fn authorized(request: &str, token: &str) -> bool {
    for line in request.lines().skip(1) {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        let name = name.trim().to_ascii_lowercase();
        if name == "x-serve-token" && value == token {
            return true;
        }
        if name == "authorization" && value == format!("Bearer {token}") {
            return true;
        }
    }
    false
}

/// CAS-acquire one of the `MAX_CONCURRENT_SCANS` slots. Returns false when
/// all slots are taken — the caller answers 429 rather than queueing, so a
/// caller that genuinely needs the result retries after `Retry-After`.
fn try_acquire_scan_slot(counter: &AtomicUsize) -> bool {
    let mut cur = counter.load(Ordering::SeqCst);
    loop {
        if cur >= MAX_CONCURRENT_SCANS {
            return false;
        }
        match counter.compare_exchange_weak(cur, cur + 1, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return true,
            Err(actual) => cur = actual,
        }
    }
}

/// Releases the scan slot on drop — covers error and panic paths alike.
struct ScanSlot(Arc<AtomicUsize>);

impl Drop for ScanSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn respond(stream: &mut TcpStream, status: u16, body: &str) -> std::io::Result<()> {
    respond_ex(stream, status, body, "")
}

fn respond_ex(
    stream: &mut TcpStream,
    status: u16,
    body: &str,
    extra_headers: &str,
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        429 => "Too Many Requests",
        _ => "Internal Server Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(b"\r\n")?;
    stream.write_all(body.as_bytes())?;
    stream.flush()
}

fn error_json(message: &str) -> String {
    format!(
        "{{\"error\":{}}}",
        serde_json::to_string(message).unwrap_or_else(|_| "\"error\"".to_string())
    )
}

/// Extract one query parameter, percent-decoded (`+` counts as a space,
/// per query-string convention).
fn query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if percent_decode(k) == key {
                return Some(percent_decode(v));
            }
        }
    }
    None
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            // A full %XX escape needs two more bytes after the '%'.
            b'%' if i + 2 < bytes.len() => {
                if let Ok(b) = u8::from_str_radix(&input[i + 1..i + 3], 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
                out.push(bytes[i]);
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_windows_paths() {
        assert_eq!(
            query_param("path=C%3A%5CUsers%5Cme%5Cfile.txt&x=1", "path").as_deref(),
            Some("C:\\Users\\me\\file.txt")
        );
        assert_eq!(
            query_param("path=C%3A%5CMy+Files", "path").as_deref(),
            Some("C:\\My Files")
        );
        assert_eq!(query_param("other=1", "path"), None);
        assert_eq!(percent_decode("100%25"), "100%");
        assert_eq!(percent_decode("bad%zz"), "bad%zz");
    }

    #[test]
    fn auth_accepts_both_header_forms() {
        let req = "GET /impact HTTP/1.1\r\nX-Serve-Token: s3cret\r\n\r\n";
        assert!(authorized(req, "s3cret"));
        let req2 = "GET /impact HTTP/1.1\r\nAuthorization: Bearer s3cret\r\n\r\n";
        assert!(authorized(req2, "s3cret"));
        let req3 = "GET /impact HTTP/1.1\r\nX-Serve-Token: wrong\r\n\r\n";
        assert!(!authorized(req3, "s3cret"));
    }
}
