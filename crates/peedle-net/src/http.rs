use std::collections::HashMap;
use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use brotli_decompressor::Decompressor as BrotliDecoder;
use flate2::read::{DeflateDecoder, GzDecoder, ZlibDecoder};
use peedle_url::percent::percent_decode;
use peedle_url::Url;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

use crate::cookies::CookieJar;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Head,
    Post,
    Put,
    Delete,
    Patch,
    Options,
    Custom(String),
}

impl HttpMethod {
    pub fn as_str(&self) -> &str {
        match self {
            HttpMethod::Get => "GET",
            HttpMethod::Head => "HEAD",
            HttpMethod::Post => "POST",
            HttpMethod::Put => "PUT",
            HttpMethod::Delete => "DELETE",
            HttpMethod::Patch => "PATCH",
            HttpMethod::Options => "OPTIONS",
            HttpMethod::Custom(s) => s.as_str(),
        }
    }

    pub fn from_str_method(s: &str) -> Self {
        match s.to_ascii_uppercase().as_str() {
            "GET" => HttpMethod::Get,
            "HEAD" => HttpMethod::Head,
            "POST" => HttpMethod::Post,
            "PUT" => HttpMethod::Put,
            "DELETE" => HttpMethod::Delete,
            "PATCH" => HttpMethod::Patch,
            "OPTIONS" => HttpMethod::Options,
            other => HttpMethod::Custom(other.to_string()),
        }
    }
}

#[derive(Clone, Debug)]
pub struct HttpRequest {
    pub method: HttpMethod,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub max_redirects: usize,
}

impl HttpRequest {
    pub fn get(url: Url) -> Self {
        Self {
            method: HttpMethod::Get,
            url,
            headers: Vec::new(),
            body: None,
            max_redirects: 10,
        }
    }
}

#[derive(Clone, Debug)]
pub struct HttpResponse {
    pub url: Url,
    pub status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn content_type(&self) -> &str {
        self.header("content-type").unwrap_or("application/octet-stream")
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

#[derive(Debug)]
pub enum HttpError {
    Io(std::io::Error),
    Tls(String),
    Protocol(String),
    TooManyRedirects,
    UnsupportedScheme(String),
    InvalidUrl(String),
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HttpError::Io(e) => write!(f, "io error: {}", e),
            HttpError::Tls(s) => write!(f, "tls error: {}", s),
            HttpError::Protocol(s) => write!(f, "protocol error: {}", s),
            HttpError::TooManyRedirects => write!(f, "too many redirects"),
            HttpError::UnsupportedScheme(s) => write!(f, "unsupported scheme: {}", s),
            HttpError::InvalidUrl(s) => write!(f, "invalid url: {}", s),
        }
    }
}

impl std::error::Error for HttpError {}

impl From<std::io::Error> for HttpError {
    fn from(e: std::io::Error) -> Self {
        HttpError::Io(e)
    }
}

enum Transport {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
}

impl Read for Transport {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Transport::Plain(s) => s.read(buf),
            Transport::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Transport {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Transport::Plain(s) => s.write(buf),
            Transport::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Transport::Plain(s) => s.flush(),
            Transport::Tls(s) => s.flush(),
        }
    }
}

type PoolKey = (String, String, u16);

#[derive(Clone)]
struct CachedEntry {
    response: HttpResponse,
    stored_at: std::time::Instant,
    max_age_secs: u64,
}

#[derive(Clone)]
pub struct HttpClient {
    tls_config: Arc<ClientConfig>,
    pool: Arc<Mutex<HashMap<PoolKey, Vec<BufReader<Transport>>>>>,
    cache: Arc<Mutex<HashMap<String, CachedEntry>>>,
    pub cookies: Arc<Mutex<CookieJar>>,
    pub user_agent: String,
    pub timeout: Duration,
    adblock_enabled: Arc<AtomicBool>,
    blocked_count: Arc<AtomicUsize>,
}

impl Default for HttpClient {
    fn default() -> Self {
        Self::new()
    }
}

pub fn default_user_agent() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"
    }
    #[cfg(target_os = "macos")]
    {
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"
    }
}

impl HttpClient {
    pub fn new() -> Self {
        Self::with_shared_cookies(Arc::new(Mutex::new(CookieJar::new())))
    }

    pub fn with_shared_cookies(cookies: Arc<Mutex<CookieJar>>) -> Self {
        let mut root_store = RootCertStore::empty();
        root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let config = ClientConfig::builder()
            .with_root_certificates(root_store)
            .with_no_client_auth();
        Self {
            tls_config: Arc::new(config),
            pool: Arc::new(Mutex::new(HashMap::new())),
            cache: Arc::new(Mutex::new(HashMap::new())),
            cookies,
            user_agent: default_user_agent().to_string(),
            timeout: Duration::from_secs(18),
            adblock_enabled: Arc::new(AtomicBool::new(true)),
            blocked_count: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn adblock_enabled(&self) -> bool {
        self.adblock_enabled.load(Ordering::Relaxed)
    }

    pub fn set_adblock_enabled(&self, enabled: bool) {
        self.adblock_enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn blocked_count(&self) -> usize {
        self.blocked_count.load(Ordering::Relaxed)
    }

    pub fn reset_blocked_count(&self) {
        self.blocked_count.store(0, Ordering::Relaxed);
    }

    pub fn clear_cache(&self) {
        self.cache.lock().unwrap().clear();
    }

    pub fn get_cached(&self, url_str: &str) -> Result<HttpResponse, HttpError> {
        if let Some(hit) = self.lookup_cache(url_str) {
            return Ok(hit);
        }
        let resp = self.get(url_str)?;
        self.store_cache(url_str, &resp);
        Ok(resp)
    }

    fn lookup_cache(&self, url_str: &str) -> Option<HttpResponse> {
        let mut cache = self.cache.lock().unwrap();
        if let Some(entry) = cache.get(url_str) {
            if entry.stored_at.elapsed().as_secs() < entry.max_age_secs {
                return Some(entry.response.clone());
            }
            cache.remove(url_str);
        }
        None
    }

    fn store_cache(&self, url_str: &str, resp: &HttpResponse) {
        if resp.status != 200 || resp.body.len() > 8 * 1024 * 1024 {
            return;
        }
        let cc = resp
            .header("cache-control")
            .unwrap_or("")
            .to_ascii_lowercase();
        if cc.contains("no-store") || cc.contains("private") {
            return;
        }
        let mut max_age = 300u64;
        if let Some(idx) = cc.find("max-age=") {
            let rest = &cc[idx + 8..];
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(v) = digits.parse::<u64>() {
                if v == 0 {
                    return;
                }
                max_age = v.min(3600);
            }
        } else if cc.contains("no-cache") {
            return;
        }
        let mut cache = self.cache.lock().unwrap();
        if cache.len() >= 256 {
            cache.clear();
        }
        cache.insert(
            url_str.to_string(),
            CachedEntry {
                response: resp.clone(),
                stored_at: std::time::Instant::now(),
                max_age_secs: max_age,
            },
        );
    }

    pub fn get(&self, url_str: &str) -> Result<HttpResponse, HttpError> {
        let url = Url::parse(url_str).map_err(|e| HttpError::InvalidUrl(e.to_string()))?;
        self.send(HttpRequest::get(url))
    }

    pub fn send(&self, mut req: HttpRequest) -> Result<HttpResponse, HttpError> {
        let mut redirects = 0usize;
        loop {
            match req.url.scheme.as_str() {
                "data" => return parse_data_url(&req.url),
                "file" => return read_file_url(&req.url),
                "about" => {
                    return Ok(HttpResponse {
                        url: req.url,
                        status: 200,
                        status_text: "OK".to_string(),
                        headers: vec![("content-type".to_string(), "text/html; charset=utf-8".to_string())],
                        body: Vec::new(),
                    });
                }
                "http" | "https" => {
                    if self.adblock_enabled.load(Ordering::Relaxed)
                        && crate::adblock::should_block_url(&req.url)
                    {
                        self.blocked_count.fetch_add(1, Ordering::Relaxed);
                        return Ok(HttpResponse {
                            url: req.url,
                            status: 204,
                            status_text: "Blocked".to_string(),
                            headers: Vec::new(),
                            body: Vec::new(),
                        });
                    }
                }
                other => return Err(HttpError::UnsupportedScheme(other.to_string())),
            }

            let resp = self.send_once(&req)?;
            if matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
                if let Some(loc) = resp.header("location") {
                    if redirects >= req.max_redirects {
                        return Err(HttpError::TooManyRedirects);
                    }
                    let next_url = req
                        .url
                        .join(loc)
                        .map_err(|e| HttpError::InvalidUrl(e.to_string()))?;
                    if resp.status == 303
                        || (matches!(resp.status, 301 | 302) && req.method == HttpMethod::Post)
                    {
                        req.method = HttpMethod::Get;
                        req.body = None;
                    }
                    req.url = next_url;
                    redirects += 1;
                    continue;
                }
            }
            return Ok(resp);
        }
    }

    fn open_transport(&self, scheme: &str, host: &str, port: u16) -> Result<BufReader<Transport>, HttpError> {
        let addr = format!("{}:{}", host, port);
        let tcp = TcpStream::connect(&addr)?;
        let _ = tcp.set_nodelay(true);
        tcp.set_read_timeout(Some(self.timeout))?;
        tcp.set_write_timeout(Some(self.timeout))?;
        let transport = if scheme == "https" {
            let server_name = ServerName::try_from(host.to_string())
                .map_err(|e| HttpError::Tls(e.to_string()))?;
            let conn = ClientConnection::new(self.tls_config.clone(), server_name)
                .map_err(|e| HttpError::Tls(e.to_string()))?;
            Transport::Tls(Box::new(StreamOwned::new(conn, tcp)))
        } else {
            Transport::Plain(tcp)
        };
        Ok(BufReader::new(transport))
    }

    fn take_pooled(&self, key: &PoolKey) -> Option<BufReader<Transport>> {
        self.pool.lock().unwrap().get_mut(key).and_then(|v| v.pop())
    }

    fn return_pooled(&self, key: PoolKey, reader: BufReader<Transport>) {
        let mut map = self.pool.lock().unwrap();
        let entry = map.entry(key).or_default();
        if entry.len() < 6 {
            entry.push(reader);
        }
    }

    fn send_once(&self, req: &HttpRequest) -> Result<HttpResponse, HttpError> {
        let host = req.url.hostname();
        if host.is_empty() {
            return Err(HttpError::InvalidUrl("missing host".to_string()));
        }
        let port = req.url.port_or_default().unwrap_or(80);
        let pool_key: PoolKey = (req.url.scheme.clone(), host.clone(), port);

        let target = req.url.request_target();
        let host_header = req.url.host_str();

        let mut wire = format!(
            "{} {} HTTP/1.1\r\nHost: {}\r\nConnection: keep-alive\r\n",
            req.method.as_str(),
            target,
            host_header
        );

        let has_ua = req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("user-agent"));
        if !has_ua {
            wire.push_str(&format!("User-Agent: {}\r\n", self.user_agent));
        }
        let has_ae = req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("accept-encoding"));
        if !has_ae {
            wire.push_str("Accept-Encoding: gzip, deflate, br\r\n");
        }
        let has_accept = req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("accept"));
        if !has_accept {
            wire.push_str("Accept: text/html,application/xhtml+xml,application/xml;q=0.9,image/webp,image/png,image/jpeg,*/*;q=0.8\r\n");
        }
        if !req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("accept-language")) {
            wire.push_str("Accept-Language: en-US,en;q=0.9\r\n");
        }
        if !req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("sec-fetch-site")) {
            wire.push_str("Sec-Fetch-Site: none\r\nSec-Fetch-Mode: navigate\r\nSec-Fetch-Dest: document\r\nUpgrade-Insecure-Requests: 1\r\n");
        }

        let cookie_header = self
            .cookies
            .lock()
            .unwrap()
            .cookie_header_for(&req.url, true);
        if !cookie_header.is_empty()
            && !req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("cookie"))
        {
            wire.push_str(&format!("Cookie: {}\r\n", cookie_header));
        }

        for (k, v) in &req.headers {
            if !k.eq_ignore_ascii_case("host") && !k.eq_ignore_ascii_case("connection") {
                wire.push_str(&format!("{}: {}\r\n", k, v));
            }
        }
        let has_cl = req
            .headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-length"));
        if let Some(ref body) = req.body {
            if !has_cl {
                wire.push_str(&format!("Content-Length: {}\r\n", body.len()));
            }
        } else if !has_cl && matches!(req.method, HttpMethod::Post | HttpMethod::Put | HttpMethod::Patch) {
            wire.push_str("Content-Length: 0\r\n");
        }
        wire.push_str("\r\n");

        let mut reused = false;
        let mut reader = match self.take_pooled(&pool_key) {
            Some(r) => {
                reused = true;
                r
            }
            None => self.open_transport(&req.url.scheme, &host, port)?,
        };

        let mut status_line = String::new();
        let write_and_status = |r: &mut BufReader<Transport>, sl: &mut String| -> std::io::Result<usize> {
            let t = r.get_mut();
            t.write_all(wire.as_bytes())?;
            if let Some(ref body) = req.body {
                t.write_all(body)?;
            }
            t.flush()?;
            sl.clear();
            r.read_line(sl)
        };

        match write_and_status(&mut reader, &mut status_line) {
            Ok(n) if n > 0 && status_line.starts_with("HTTP/") => {}
            _ if reused => {
                reader = self.open_transport(&req.url.scheme, &host, port)?;
                let n = write_and_status(&mut reader, &mut status_line)?;
                if n == 0 {
                    return Err(HttpError::Protocol("empty http response".to_string()));
                }
            }
            Ok(_) => return Err(HttpError::Protocol("empty http response".to_string())),
            Err(e) => return Err(HttpError::Io(e)),
        }

        let status_trimmed = status_line.trim_end_matches(['\r', '\n']);
        let mut parts = status_trimmed.splitn(3, ' ');
        let version = parts
            .next()
            .ok_or_else(|| HttpError::Protocol("missing http version".to_string()))?;
        let status: u16 = parts
            .next()
            .ok_or_else(|| HttpError::Protocol("missing status code".to_string()))?
            .parse()
            .map_err(|_| HttpError::Protocol("invalid status code".to_string()))?;
        let status_text = parts.next().unwrap_or("").to_string();

        let mut headers = Vec::new();
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line)?;
            if n == 0 {
                break;
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                break;
            }
            if let Some(colon) = trimmed.find(':') {
                let name = trimmed[..colon].trim().to_ascii_lowercase();
                let value = trimmed[colon + 1..].trim().to_string();
                if name == "set-cookie" {
                    self.cookies
                        .lock()
                        .unwrap()
                        .set_from_header(&req.url, &value);
                }
                headers.push((name, value));
            }
        }

        let is_chunked = headers.iter().any(|(k, v)| {
            k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked")
        });
        let content_length = headers
            .iter()
            .find(|(k, _)| k == "content-length")
            .and_then(|(_, v)| v.parse::<usize>().ok());
        let conn_close = headers.iter().any(|(k, v)| {
            k == "connection" && v.to_ascii_lowercase().contains("close")
        }) || version == "HTTP/1.0";

        let mut can_keep_alive = !conn_close;
        let raw_body = if req.method == HttpMethod::Head || status == 204 || status == 304 {
            Vec::new()
        } else if is_chunked {
            read_chunked(&mut reader)?
        } else if let Some(len) = content_length {
            let mut buf = vec![0u8; len];
            reader.read_exact(&mut buf)?;
            buf
        } else {
            can_keep_alive = false;
            let mut buf = Vec::new();
            let _ = reader.read_to_end(&mut buf);
            buf
        };

        if can_keep_alive {
            self.return_pooled(pool_key, reader);
        }

        let content_encoding = headers
            .iter()
            .find(|(k, _)| k == "content-encoding")
            .map(|(_, v)| v.to_ascii_lowercase());

        let body = match content_encoding.as_deref() {
            Some("gzip") | Some("x-gzip") => {
                let mut dec = GzDecoder::new(&raw_body[..]);
                let mut out = Vec::new();
                match dec.read_to_end(&mut out) {
                    Ok(_) => out,
                    Err(_) => raw_body,
                }
            }
            Some("deflate") => {
                let mut out = Vec::new();
                if ZlibDecoder::new(&raw_body[..]).read_to_end(&mut out).is_ok() {
                    out
                } else {
                    out.clear();
                    if DeflateDecoder::new(&raw_body[..]).read_to_end(&mut out).is_ok() {
                        out
                    } else {
                        raw_body
                    }
                }
            }
            Some("br") => {
                let mut dec = BrotliDecoder::new(&raw_body[..], 4096);
                let mut out = Vec::new();
                match dec.read_to_end(&mut out) {
                    Ok(_) => out,
                    Err(_) => raw_body,
                }
            }
            _ => raw_body,
        };

        Ok(HttpResponse {
            url: req.url.clone(),
            status,
            status_text,
            headers,
            body,
        })
    }
}

fn read_chunked<R: BufRead>(reader: &mut R) -> Result<Vec<u8>, HttpError> {
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        let n = reader.read_line(&mut size_line)?;
        if n == 0 {
            break;
        }
        let hex = size_line
            .trim()
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        if hex.is_empty() {
            continue;
        }
        let chunk_len = usize::from_str_radix(hex, 16)
            .map_err(|_| HttpError::Protocol("invalid chunk size".to_string()))?;
        if chunk_len == 0 {
            loop {
                let mut trailer = String::new();
                let tn = reader.read_line(&mut trailer)?;
                if tn == 0 || trailer == "\r\n" || trailer == "\n" {
                    break;
                }
            }
            break;
        }
        let mut chunk = vec![0u8; chunk_len];
        reader.read_exact(&mut chunk)?;
        out.extend_from_slice(&chunk);
        let mut line_end = String::new();
        let _ = reader.read_line(&mut line_end);
    }
    Ok(out)
}

pub fn parse_data_url(url: &Url) -> Result<HttpResponse, HttpError> {
    let href = url.href();
    let without_frag = href.split('#').next().unwrap_or(&href);
    let fallback = url.pathname();
    let raw = without_frag
        .strip_prefix("data:")
        .or_else(|| without_frag.strip_prefix("DATA:"))
        .unwrap_or(&fallback);
    let Some(comma) = raw.find(',') else {
        return Err(HttpError::InvalidUrl("data url missing comma".to_string()));
    };
    let meta = raw[..comma].trim();
    let payload = &raw[comma + 1..];
    let lower_meta = meta.to_ascii_lowercase();
    let is_base64 = lower_meta.ends_with(";base64") || lower_meta == "base64";
    let mime = if is_base64 {
        let trim_len = if lower_meta.ends_with(";base64") {
            meta.len() - 7
        } else {
            0
        };
        meta[..trim_len].trim()
    } else {
        meta
    };
    let content_type = if mime.is_empty() {
        "text/plain;charset=US-ASCII".to_string()
    } else {
        mime.to_string()
    };
    let decoded_pct = percent_decode(payload.as_bytes());
    let body = if is_base64 {
        let mut cleaned: Vec<u8> = decoded_pct
            .into_iter()
            .filter(|b| !b.is_ascii_whitespace())
            .collect();
        while cleaned.len() % 4 != 0 {
            cleaned.push(b'=');
        }
        base64::engine::general_purpose::STANDARD
            .decode(&cleaned)
            .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(cleaned.trim_ascii_end()))
            .unwrap_or_else(|_| percent_decode(payload.as_bytes()))
    } else {
        decoded_pct
    };
    Ok(HttpResponse {
        url: url.clone(),
        status: 200,
        status_text: "OK".to_string(),
        headers: vec![("content-type".to_string(), content_type)],
        body,
    })
}

fn read_file_url(url: &Url) -> Result<HttpResponse, HttpError> {
    let path_str = String::from_utf8_lossy(&percent_decode(url.pathname().as_bytes())).into_owned();
    let bytes = std::fs::read(&path_str)?;
    let ext = std::path::Path::new(&path_str)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mime = match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "xml" => "application/xml; charset=utf-8",
        "xhtml" | "xht" => "application/xhtml+xml; charset=utf-8",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    };
    Ok(HttpResponse {
        url: url.clone(),
        status: 200,
        status_text: "OK".to_string(),
        headers: vec![("content-type".to_string(), mime.to_string())],
        body: bytes,
    })
}
