// A strict, small HTTP/1.1 subset: GET, HEAD and PUT with Content-Length. No chunked bodies, no
// header folding, 8 KiB for the request line plus headers, ASCII only. Anything else is refused,
// so a malformed or hostile request never gets far.

use std::io::{Read, Write};
use std::net::TcpStream;

pub const MAX_HEAD: usize = 8192;
const MAX_HEADERS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Head,
    Put,
}

#[derive(Debug)]
pub struct Request {
    pub method: Method,
    pub path: String,  // raw path, before '?'
    pub query: String, // raw query, after '?'
    pub host: Option<String>,
    pub content_length: Option<u64>,
    pub range: Option<String>,
    pub keep_alive: bool,
    pub expect_continue: bool,
}

#[derive(Debug)]
pub enum HttpError {
    Closed,                    // the peer closed between requests: not an error
    Io(#[allow(dead_code)] std::io::Error), // timeout or reset
    Bad(u16, &'static str),    // reply with this status, then close
}

impl From<std::io::Error> for HttpError {
    fn from(e: std::io::Error) -> Self {
        HttpError::Io(e)
    }
}

/// Reads requests from a connection. Bytes read past the end of the head stay in `buf` and are
/// the start of the body (or of the next request).
pub struct Conn {
    pub stream: TcpStream,
    buf: Box<[u8; MAX_HEAD]>,
    start: usize,
    end: usize,
    /// Body bytes of the current request not read yet. A reply sent while this is non-zero
    /// closes the connection (the rest of the body is still on the wire).
    pub body_pending: u64,
    /// The server's id for this connection (lets a resumed upload cut off a stale one).
    pub id: u64,
}

fn find_head_end(b: &[u8]) -> Option<usize> {
    b.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
}

fn is_tchar(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&c)
}

impl Conn {
    pub fn new(stream: TcpStream) -> Conn {
        Conn { stream, buf: Box::new([0; MAX_HEAD]), start: 0, end: 0, body_pending: 0, id: 0 }
    }

    pub fn read_request(&mut self) -> Result<Request, HttpError> {
        // move leftover bytes to the front
        if self.start > 0 {
            self.buf.copy_within(self.start..self.end, 0);
            self.end -= self.start;
            self.start = 0;
        }
        let head_len = loop {
            if let Some(n) = find_head_end(&self.buf[..self.end]) {
                break n;
            }
            if self.end == MAX_HEAD {
                return Err(HttpError::Bad(431, "Request header too large"));
            }
            let n = match self.stream.read(&mut self.buf[self.end..]) {
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    return Err(if self.end == 0 { HttpError::Closed } else { HttpError::Io(e) });
                }
            };
            if n == 0 {
                return Err(if self.end == 0 { HttpError::Closed } else { HttpError::Bad(400, "Bad request") });
            }
            self.end += n;
        };
        let req = parse_head(&self.buf[..head_len - 4])?;
        self.start = head_len;
        self.body_pending = req.content_length.unwrap_or(0);
        Ok(req)
    }

    /// Body bytes that arrived together with the head.
    pub fn take_buffered(&mut self, max: usize) -> &[u8] {
        let n = (self.end - self.start).min(max);
        let s = self.start;
        self.start += n;
        &self.buf[s..s + n]
    }

}

pub fn parse_head(head: &[u8]) -> Result<Request, HttpError> {
    const BAD: HttpError = HttpError::Bad(400, "Bad request");
    if !head.iter().all(|&c| c == b'\r' || c == b'\n' || c == b'\t' || (0x20..0x7f).contains(&c)) {
        return Err(BAD);
    }
    let text = std::str::from_utf8(head).map_err(|_| BAD)?;
    let mut lines = text.split("\r\n");
    let line = lines.next().ok_or(BAD)?;
    let mut parts = line.split(' ');
    let (m, target, ver) = (parts.next().ok_or(BAD)?, parts.next().ok_or(BAD)?, parts.next().ok_or(BAD)?);
    if parts.next().is_some() {
        return Err(BAD);
    }
    let method = match m {
        "GET" => Method::Get,
        "HEAD" => Method::Head,
        "PUT" => Method::Put,
        _ if !m.is_empty() && m.bytes().all(|c| c.is_ascii_uppercase()) => {
            return Err(HttpError::Bad(405, "Method not allowed"))
        }
        _ => return Err(BAD),
    };
    let http10 = match ver {
        "HTTP/1.1" => false,
        "HTTP/1.0" => true,
        _ => return Err(HttpError::Bad(505, "HTTP version not supported")),
    };
    if !target.starts_with('/') || target.bytes().any(|c| c <= 0x20 || c == 0x7f || c == b'#') {
        return Err(BAD);
    }
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.to_string(), String::new()),
    };
    let mut req = Request {
        method,
        path,
        query,
        host: None,
        content_length: None,
        range: None,
        keep_alive: !http10,
        expect_continue: false,
    };
    let mut count = 0;
    for l in lines {
        count += 1;
        if count > MAX_HEADERS {
            return Err(HttpError::Bad(431, "Too many headers"));
        }
        if l.starts_with(' ') || l.starts_with('\t') {
            return Err(BAD); // obsolete line folding
        }
        let (name, value) = l.split_once(':').ok_or(BAD)?;
        if name.is_empty() || !name.bytes().all(is_tchar) {
            return Err(BAD);
        }
        let value = value.trim_matches([' ', '\t']);
        let lname = name.to_ascii_lowercase();
        match lname.as_str() {
            "host" => {
                if req.host.is_some() {
                    return Err(BAD);
                }
                req.host = Some(value.to_ascii_lowercase());
            }
            "content-length" => {
                if req.content_length.is_some() || value.is_empty() || value.len() > 19 || !value.bytes().all(|c| c.is_ascii_digit()) {
                    return Err(BAD);
                }
                req.content_length = Some(value.parse().map_err(|_| BAD)?);
            }
            "transfer-encoding" => return Err(HttpError::Bad(501, "Chunked bodies are not supported")),
            "range" => req.range = Some(value.to_string()),
            "connection" => {
                let v = value.to_ascii_lowercase();
                if v.split(',').any(|t| t.trim() == "close") {
                    req.keep_alive = false;
                } else if v.split(',').any(|t| t.trim() == "keep-alive") {
                    req.keep_alive = true;
                }
            }
            "expect" => {
                if !value.eq_ignore_ascii_case("100-continue") {
                    return Err(HttpError::Bad(417, "Expectation failed"));
                }
                req.expect_continue = !http10;
            }
            _ => {}
        }
    }
    if !http10 && req.host.is_none() {
        return Err(BAD);
    }
    Ok(req)
}

/// Parse a single "bytes=a-b" range against `size`. Ok(None) = no (usable) range, send it all;
/// Err(()) = unsatisfiable (416).
pub fn parse_range(h: &str, size: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(spec) = h.trim().strip_prefix("bytes=") else { return Ok(None) };
    if spec.contains(',') {
        return Ok(None); // several ranges: just send everything
    }
    let Some((a, b)) = spec.trim().split_once('-') else { return Ok(None) };
    let num = |s: &str| -> Option<u64> {
        if s.is_empty() || s.len() > 19 || !s.bytes().all(|c| c.is_ascii_digit()) {
            None
        } else {
            s.parse().ok()
        }
    };
    if a.is_empty() {
        // suffix: the last n bytes
        let Some(n) = num(b) else { return Ok(None) };
        if n == 0 || size == 0 {
            return Err(());
        }
        let n = n.min(size);
        return Ok(Some((size - n, size - 1)));
    }
    let Some(start) = num(a) else { return Ok(None) };
    if start >= size {
        return Err(());
    }
    let end = if b.is_empty() {
        size - 1
    } else {
        match num(b) {
            Some(e) if e >= start => e.min(size - 1),
            _ => return Ok(None),
        }
    };
    Ok(Some((start, end)))
}

pub fn reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        206 => "Partial Content",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        411 => "Length Required",
        413 => "Content Too Large",
        416 => "Range Not Satisfiable",
        417 => "Expectation Failed",
        421 => "Misdirected Request",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        505 => "HTTP Version Not Supported",
        507 => "Insufficient Storage",
        _ => "Error",
    }
}

/// Response head with the headers every qdrop response carries. `extra` lines end in "\r\n".
pub fn head(code: u16, ctype: &str, len: u64, keep_alive: bool, extra: &str) -> String {
    format!(
        "HTTP/1.1 {code} {}\r\nContent-Type: {ctype}\r\nContent-Length: {len}\r\nCache-Control: no-store\r\n\
         Referrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\n\
         Cross-Origin-Resource-Policy: same-origin\r\nCross-Origin-Opener-Policy: same-origin\r\n\
         Connection: {}\r\n{extra}\r\n",
        reason(code),
        if keep_alive { "keep-alive" } else { "close" }
    )
}

pub fn send_simple(stream: &mut TcpStream, code: u16, ctype: &str, body: &[u8], keep_alive: bool, extra: &str, head_only: bool) -> std::io::Result<()> {
    let h = head(code, ctype, body.len() as u64, keep_alive, extra);
    let mut out = Vec::with_capacity(h.len() + body.len());
    out.extend_from_slice(h.as_bytes());
    if !head_only {
        out.extend_from_slice(body);
    }
    stream.write_all(&out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Result<Request, HttpError> {
        parse_head(s.as_bytes())
    }

    #[test]
    fn parses_basic() {
        let r = p("GET /ABC/f/1/x.jpg?q=1 HTTP/1.1\r\nHost: 192.168.1.5:28317\r\nRange: bytes=0-").unwrap();
        assert_eq!(r.method, Method::Get);
        assert_eq!(r.path, "/ABC/f/1/x.jpg");
        assert_eq!(r.query, "q=1");
        assert_eq!(r.host.as_deref(), Some("192.168.1.5:28317"));
        assert!(r.keep_alive);
    }

    #[test]
    fn rejects_bad() {
        assert!(matches!(p("GET / HTTP/1.1"), Err(HttpError::Bad(400, _)))); // no Host
        assert!(matches!(p("POST / HTTP/1.1\r\nHost: a"), Err(HttpError::Bad(405, _))));
        assert!(matches!(p("GET / HTTP/2\r\nHost: a"), Err(HttpError::Bad(505, _))));
        assert!(matches!(p("GET  / HTTP/1.1\r\nHost: a"), Err(HttpError::Bad(400, _))));
        assert!(matches!(p("GET http://x/ HTTP/1.1\r\nHost: a"), Err(HttpError::Bad(400, _))));
        assert!(matches!(p("PUT / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked"), Err(HttpError::Bad(501, _))));
        assert!(matches!(p("PUT / HTTP/1.1\r\nHost: a\r\nContent-Length: 1\r\nContent-Length: 1"), Err(HttpError::Bad(400, _))));
        assert!(matches!(p("PUT / HTTP/1.1\r\nHost: a\r\nContent-Length: -1"), Err(HttpError::Bad(400, _))));
        assert!(matches!(p("PUT / HTTP/1.1\r\nHost: a\r\nContent-Length: 99999999999999999999"), Err(HttpError::Bad(400, _))));
        assert!(matches!(p("GET / HTTP/1.1\r\nHost: a\r\n folded"), Err(HttpError::Bad(400, _))));
        assert!(matches!(p("GET / HTTP/1.1\r\nHost: a\r\nX\u{1}: y"), Err(HttpError::Bad(400, _))));
        assert!(matches!(p("GET /\u{e9} HTTP/1.1\r\nHost: a"), Err(HttpError::Bad(400, _))));
        assert!(matches!(p("GET / HTTP/1.1\r\nHost: a\r\nHost: b"), Err(HttpError::Bad(400, _))));
    }

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-", 10), Ok(Some((0, 9))));
        assert_eq!(parse_range("bytes=2-4", 10), Ok(Some((2, 4))));
        assert_eq!(parse_range("bytes=2-400", 10), Ok(Some((2, 9))));
        assert_eq!(parse_range("bytes=-3", 10), Ok(Some((7, 9))));
        assert_eq!(parse_range("bytes=-30", 10), Ok(Some((0, 9))));
        assert_eq!(parse_range("bytes=10-", 10), Err(()));
        assert_eq!(parse_range("bytes=5-2", 10), Ok(None));
        assert_eq!(parse_range("bytes=0-1,3-4", 10), Ok(None));
        assert_eq!(parse_range("items=0-1", 10), Ok(None));
        assert_eq!(parse_range("bytes=-0", 10), Err(()));
    }
}
