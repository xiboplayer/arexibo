// Xibo player Rust implementation, (c) 2022-2024 Georg Brandl.
// Licensed under the GNU AGPL, version 3 or later.

//! Internal webserver to point the webview to.

use std::{sync::Arc, fs, io::Read, io::Seek, thread, collections::HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;
use anyhow::{anyhow, bail, ensure, Context, Result};
use itertools::Itertools;
use tiny_http::{Request, Response, ResponseBox, Header, StatusCode};

use crate::util::percent_decode;


pub struct Server {
    dir: PathBuf,
    server: tiny_http::Server,
}

impl Server {
    pub fn new(dir: PathBuf, port: u16) -> Result<Self> {
        let server = tiny_http::Server::http(("127.0.0.1", port))
            .map_err(|e| anyhow!(e))?;
        let dir = dir.canonicalize().context("getting canonical server dir name")?;
        Ok(Self { dir, server })
    }

    pub fn port(&self) -> u16 {
        self.server.server_addr().to_ip().expect("IP address").port()
    }

    pub fn start_pool(self) {
        let port = self.port();
        let server = Arc::new(self.server);
        for _ in 0..4 {
            let server = server.clone();
            let dir = self.dir.clone();
            thread::spawn(move || {
                loop {
                    let req = match server.recv() {
                        Ok(req) => req,
                        Err(e) => {
                            log::error!("web server closed its port, opening it again: {e}");
                            Self::reopen(&dir, port).start_pool();
                            // this server still gets requests from its open connections
                            continue;
                        }
                    };
                    match Self::serve(&dir, &req) {
                        Ok(resp) => {  let _ = req.respond(resp); }
                        Err(e) => {
                            log::warn!("processing HTTP req {}: {:#}", req.url(), e);
                            let _ = req.respond(Response::empty(500));
                        }
                    }
                }
            });
        }
    }

    /// Open the port again, which the webview already knows.
    fn reopen(dir: &Path, port: u16) -> Self {
        loop {
            // the cause, such as too many open files, may last
            thread::sleep(Duration::from_secs(1));
            match Self::new(dir.into(), port) {
                Ok(server) => return server,
                Err(e) => log::error!("opening web server port {port}: {e:#}"),
            }
        }
    }

    /// Serve a single HTTP request.
    fn serve(dir: &Path, req: &Request) -> Result<ResponseBox> {
        log::debug!("HTTP request: {}", req.url());
        Ok(match req.url() {
            // built-in files?
            "/favicon.ico" => Response::from_data(b"").boxed(),
            "/splash.jpg" => Response::from_data(SPLASH_JPG).boxed(),
            "/0.xlf.html" => Response::from_data(SPLASH_HTML).boxed(),

            // SDK duration callbacks — just ACK them; arexibo uses XLF durations
            "/duration/set" | "/duration/extend" | "/duration/expire" =>
                Response::from_data(b"{}").with_header(
                    Header::from_bytes(b"Content-Type", b"application/json").unwrap()
                ).boxed(),

            // any other static files
            url => {
                let parts = url.split('?').collect_vec();
                let path = dir.join(parts[0].strip_prefix('/').unwrap_or(parts[0]));

                let canonical_path = match path.canonicalize() {
                    Ok(p) if p.starts_with(dir) => p,
                    Ok(_) => {
                        log::warn!("processing HTTP req {}: 403 path outside cache dir", req.url());
                        return Ok(Response::empty(403).boxed());
                    }
                    Err(e) => {
                        log::warn!("processing HTTP req {}: 404 canonicalize: {e}", req.url());
                        return Ok(Response::empty(404).boxed());
                    }
                };
                let ext = canonical_path.extension().and_then(|e| e.to_str());

                let query_params = parts.get(1).map(|par| par.split('&').map(|p| {
                    let mut kv = p.split('=');
                    let k = percent_decode(kv.next().unwrap_or(""));
                    let v = percent_decode(kv.next().unwrap_or(""));
                    (k, v)
                }).collect::<HashMap<_, _>>()).unwrap_or_default();

                if !canonical_path.is_file() {
                    log::warn!("processing HTTP req {}: 404 not found", req.url());
                    return Ok(Response::empty(404).boxed());
                }
                let mut fp = fs::File::open(&canonical_path)?;

                // implement replacing [[ViewPortWidth]] by requested width
                if ext == Some("html") && query_params.contains_key("w") {
                    let mut data = Vec::new();
                    fp.read_to_end(&mut data)?;
                    if let Some(i) = (0..data.len())
                        .find(|&i| data[i..].starts_with(b"[[ViewPortWidth]]")) {
                        let mut new_data = data[..i].to_vec();
                        new_data.extend_from_slice(query_params["w"].as_bytes());
                        new_data.extend_from_slice(&data[i + 17..]);
                        data = new_data;
                    }

                    return Ok(Response::from_data(data)
                        .with_header(Header::from_bytes(b"Content-Type",
                                                        b"text/html").unwrap())
                        .boxed());
                }

                // implement HTTP Range query for gstreamer
                for h in req.headers() {
                    if h.field.equiv("Range") {
                        let total_size = fp.metadata()?.len();
                        let (from, to, size) = parse_range(total_size, h.value.as_ref())?;
                        fp.seek(std::io::SeekFrom::Start(from))?;
                        let stream = fp.take(size);

                        let range = format!("bytes {from}-{to}/{total_size}");
                        return Ok(Response::new(
                            StatusCode(206),
                            vec![
                                Header::from_bytes(b"Content-Range", range).unwrap(),
                                Header::from_bytes(b"Content-Type", b"video/mp4").unwrap(),
                            ],
                            stream,
                            Some(size as usize),
                            None
                        ).with_chunked_threshold(usize::MAX).boxed());
                    }
                }

                // guess the MIME type based on filename
                let ctype = match ext {
                    Some("html") => "text/html",
                    Some("js" | "mjs") => "text/javascript",
                    Some("ttf" | "otf") => "application/font-sfnt",
                    Some("jpg" | "jpeg") => "image/jpeg",
                    Some("png") => "image/png",
                    Some("pdf") => "application/pdf",
                    Some("mp4") => "video/mp4",
                    Some("avi") => "video/avi",
                    Some("ogv") => "video/ogg",
                    Some("webm") => "video/webm",
                    _ => "",
                };

                Response::from_file(fp)
                    // for gstreamer, need a response with Content-Length => no chunked
                    .with_chunked_threshold(usize::MAX)
                    .with_header(Header::from_bytes(b"Content-Type", ctype).unwrap())
                    .boxed()
            }
        })
    }
}

const SPLASH_HTML: &[u8] = br#"<!DOCTYPE html>
<html>
<head>
<script src="qrc:///qtwebchannel/qwebchannel.js"></script>
<script>
new QWebChannel(qt.webChannelTransport, function(channel) {
  window.arexiboGui = channel.objects.arexibo;
  window.arexiboGui.jsLayoutInit(0, 1920, 1080);
});
</script>
</head>
<body style="margin: 0">
<img style="display: block; width: 100%; height: 100%" src="splash.jpg">
</body>
</html>
"#;

const SPLASH_JPG: &[u8] = include_bytes!("../assets/splash.jpg");


/// Parse a HTTP Range header.
fn parse_range(total_size: u64, header: &str) -> Result<(u64, u64, u64)> {
    let mut parts = header.split(&['=', '-'][..]);
    let (from, to) = match parts.next_tuple() {
        Some(("bytes", from, to)) => {
            (from.parse().unwrap_or(0), to.parse().unwrap_or(total_size - 1))
        }
        _ => bail!("invalid Range header")
    };
    ensure!(from <= to && to < total_size, "invalid Range from/to");
    let size = to - from + 1;
    Ok((from, to, size))
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    use std::time::Instant;
    use super::*;

    /// Request the empty favicon and return whether it was answered.
    fn get(conn: &mut TcpStream) -> std::io::Result<bool> {
        conn.set_read_timeout(Some(Duration::from_secs(5)))?;
        conn.write_all(b"GET /favicon.ico HTTP/1.1\r\nHost: localhost\r\n\r\n")?;
        let mut answer = Vec::new();
        let mut buf = [0; 1024];
        while !answer.ends_with(b"\r\n\r\n") {
            match conn.read(&mut buf)? {
                0 => return Ok(false),
                n => answer.extend_from_slice(&buf[..n]),
            }
        }
        Ok(answer.starts_with(b"HTTP/1.1 200"))
    }

    #[test]
    fn serves_after_urls_without_slash() {
        let server = Server::new(std::env::temp_dir(), 0).unwrap();
        let addr = ("127.0.0.1", server.port());
        server.start_pool();

        for _ in 0..4 { // one for each thread
            let mut conn = TcpStream::connect(addr).unwrap();
            conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            conn.write_all(b"GET ?x HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
            let mut answer = String::new();
            conn.read_to_string(&mut answer).unwrap();
            assert!(answer.starts_with("HTTP/1.1 404"), "{answer}");
        }
        assert!(get(&mut TcpStream::connect(addr).unwrap()).unwrap());
    }

    #[test]
    fn serves_again_after_failed_accept() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = listener.try_clone().unwrap();
        let server = tiny_http::Server::from_listener(listener, None).unwrap();
        Server { dir: std::env::temp_dir(), server }.start_pool();

        let mut open_conn = TcpStream::connect(addr).unwrap();
        assert!(get(&mut open_conn).unwrap());

        // the accept() after the next connection does not block, but fails
        handle.set_nonblocking(true).unwrap();
        drop(handle);
        assert!(get(&mut TcpStream::connect(addr).unwrap()).unwrap());
        thread::sleep(Duration::from_millis(200));

        let start = Instant::now();
        while !TcpStream::connect(addr).and_then(|mut conn| get(&mut conn)).unwrap_or(false) {
            assert!(start.elapsed() < Duration::from_secs(10), "no new connection is served");
            thread::sleep(Duration::from_millis(50));
        }
        assert!(get(&mut open_conn).unwrap());
    }
}
