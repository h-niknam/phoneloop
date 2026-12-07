//! Network calls from the HTTP log lines apps already write in debug builds: OkHttp's
//! HttpLoggingInterceptor (also Retrofit, and Ktor's OkHttp format), Ktor's Logging plugin and
//! Dio's LogInterceptor (Flutter). No proxy: only what the app prints. One call per request:
//! method, URL, status (or the error) and time. Bodies and headers are ignored.

use std::collections::HashMap;

const METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];
/// A request with no answer after this long is dropped.
const PENDING_MS: i64 = 120_000;

#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub method: String,
    pub url: String,
    pub status: Option<u16>,
    pub ms: Option<u64>,
    pub error: Option<String>,
}

impl Call {
    pub fn ok(&self) -> bool {
        self.error.is_none() && self.status.map(|s| s < 400).unwrap_or(false)
    }

    /// "/api/order" (no scheme, host or query).
    pub fn path(&self) -> String {
        let rest = self.url.split_once("://").map(|(_, r)| r).unwrap_or(&self.url);
        let path = rest.find('/').map(|i| &rest[i..]).unwrap_or("/");
        path.split(['?', '#']).next().unwrap_or("/").to_string()
    }

    pub fn host(&self) -> String {
        let rest = self.url.split_once("://").map(|(_, r)| r).unwrap_or(&self.url);
        rest.split(['/', '?', '#']).next().unwrap_or("").to_string()
    }

    /// "POST /api/order → 500 (1.2 s)", "GET /api/cart → 200 (88 ms)", "GET /x → failed: timeout".
    pub fn text(&self) -> String {
        let method = if self.method.is_empty() { "Call" } else { &self.method };
        let result = match (&self.error, self.status) {
            (Some(e), None) => format!("failed: {}", crate::util::truncate(e, 60)),
            (_, Some(s)) => s.to_string(),
            (None, None) => "?".into(),
        };
        let time = match self.ms {
            Some(ms) if ms >= 1000 => format!(" ({:.1} s)", ms as f64 / 1000.0),
            Some(ms) => format!(" ({ms} ms)"),
            None => String::new(),
        };
        format!("{method} {} → {result}{time}", self.path())
    }
}

struct Pending {
    pid: u32,
    method: String,
    url: String,
    t: i64,
}

#[derive(Default, Clone, Copy, PartialEq)]
enum DioPart {
    #[default]
    None,
    Request,
    Response,
    Error,
}

#[derive(Default)]
struct Dio {
    part: DioPart,
    url: Option<String>,
}

#[derive(Default)]
struct Ktor {
    url: Option<String>,
    status: Option<u16>,
}

#[derive(Default)]
pub struct HttpLog {
    pending: Vec<Pending>,
    dio: HashMap<u32, Dio>,
    ktor: HashMap<u32, Ktor>,
}

fn is_url(s: &str) -> bool {
    s.starts_with("http://") || s.starts_with("https://")
}

fn first_url(s: &str) -> Option<String> {
    s.split_whitespace().find(|w| is_url(w)).map(|w| w.trim_end_matches([',', ')']).to_string())
}

/// "(1200ms, 45-byte body)" → 1200
fn okhttp_ms(s: &str) -> Option<u64> {
    let open = s.rfind('(')?;
    let inner = &s[open + 1..];
    let end = inner.find("ms")?;
    inner[..end].trim().parse().ok()
}

impl HttpLog {
    /// Feeds one app log line (`t` in phone ms). Returns a call when this line finishes one.
    pub fn feed(&mut self, pid: u32, t: i64, msg: &str) -> Option<Call> {
        self.pending.retain(|p| t - p.t < PENDING_MS);
        let m = msg.trim();
        self.okhttp(pid, t, m).or_else(|| self.ktor(pid, t, m)).or_else(|| self.dio(pid, t, m))
    }

    fn request(&mut self, pid: u32, t: i64, method: &str, url: &str) {
        self.pending.push(Pending { pid, method: method.to_string(), url: url.to_string(), t });
        if self.pending.len() > 200 {
            self.pending.remove(0);
        }
    }

    /// The oldest request of this app for `url` (or any, for an error that names no URL).
    fn answer(&mut self, pid: u32, url: Option<&str>) -> Option<Pending> {
        let i = self.pending.iter().position(|p| p.pid == pid && url.map(|u| p.url == u).unwrap_or(true))?;
        Some(self.pending.remove(i))
    }

    fn finish(&mut self, pid: u32, t: i64, url: Option<String>, status: Option<u16>, ms: Option<u64>, error: Option<String>) -> Option<Call> {
        let req = self.answer(pid, url.as_deref());
        let url = url.or_else(|| req.as_ref().map(|r| r.url.clone()))?;
        Some(Call {
            method: req.as_ref().map(|r| r.method.clone()).unwrap_or_default(),
            ms: ms.or_else(|| req.as_ref().map(|r| (t - r.t).max(0) as u64)),
            url,
            status,
            error,
        })
    }

    // --> POST https://api.x.dev/order (12-byte body)
    // <-- 500 Internal Server Error https://api.x.dev/order (1200ms, 45-byte body)
    // <-- HTTP FAILED: java.net.UnknownHostException: Unable to resolve host "api.x.dev"
    fn okhttp(&mut self, pid: u32, t: i64, m: &str) -> Option<Call> {
        if let Some(rest) = m.strip_prefix("--> ") {
            let mut it = rest.split_whitespace();
            let (method, url) = (it.next()?, it.next()?);
            if METHODS.contains(&method) && is_url(url) {
                self.request(pid, t, method, url);
            }
            return None;
        }
        let rest = m.strip_prefix("<-- ")?;
        if let Some(err) = rest.strip_prefix("HTTP FAILED: ") {
            return self.finish(pid, t, None, None, None, Some(err.to_string()));
        }
        let code: u16 = rest.split_whitespace().next()?.parse().ok().filter(|c| (100..600).contains(c))?;
        let url = first_url(rest)?;
        self.finish(pid, t, Some(url), Some(code), okhttp_ms(rest), None)
    }

    // REQUEST: https://api.x.dev/order
    // METHOD: HttpMethod(value=POST)
    // RESPONSE: 500 Internal Server Error
    // METHOD: HttpMethod(value=POST)
    // FROM: https://api.x.dev/order
    // REQUEST https://api.x.dev/order failed with exception: java.net.UnknownHostException: ...
    fn ktor(&mut self, pid: u32, t: i64, m: &str) -> Option<Call> {
        if let Some(rest) = m.strip_prefix("REQUEST: ") {
            let url = rest.trim();
            if is_url(url) {
                self.ktor.entry(pid).or_default().url = Some(url.to_string());
            }
            return None;
        }
        if let Some(rest) = m.strip_prefix("METHOD: HttpMethod(value=") {
            let method = rest.trim_end_matches(')').to_string();
            let k = self.ktor.entry(pid).or_default();
            if k.status.is_none() {
                if let Some(url) = k.url.take() {
                    self.request(pid, t, &method, &url);
                }
            }
            return None;
        }
        if let Some(rest) = m.strip_prefix("RESPONSE: ") {
            if let Some(code) = rest.split_whitespace().next().and_then(|c| c.parse::<u16>().ok()) {
                self.ktor.entry(pid).or_default().status = Some(code);
            }
            return None;
        }
        if let Some(rest) = m.strip_prefix("FROM: ") {
            let status = self.ktor.entry(pid).or_default().status.take()?;
            return self.finish(pid, t, Some(rest.trim().to_string()), Some(status), None, None);
        }
        if let Some(rest) = m.strip_prefix("REQUEST ") {
            if let Some((url, err)) = rest.split_once(" failed with exception: ") {
                if is_url(url) {
                    return self.finish(pid, t, Some(url.to_string()), None, None, Some(err.to_string()));
                }
            }
        }
        None
    }

    // *** Request ***            *** Response ***          *** DioException ***:
    // uri: https://api.x.dev/o   uri: https://api.x.dev/o  uri: https://api.x.dev/o
    // method: POST               statusCode: 500           DioException [bad response]: ... status code of 404 ...
    fn dio(&mut self, pid: u32, t: i64, m: &str) -> Option<Call> {
        if m.starts_with("*** Request ***") {
            self.dio.insert(pid, Dio { part: DioPart::Request, ..Default::default() });
            return None;
        }
        if m.starts_with("*** Response ***") {
            self.dio.insert(pid, Dio { part: DioPart::Response, ..Default::default() });
            return None;
        }
        if m.starts_with("*** DioException ***") || m.starts_with("*** DioError ***") {
            self.dio.insert(pid, Dio { part: DioPart::Error, ..Default::default() });
            return None;
        }
        let d = self.dio.get_mut(&pid)?;
        if d.part == DioPart::None {
            return None;
        }
        if let Some(url) = m.strip_prefix("uri: ") {
            d.url = Some(url.trim().to_string());
            return None;
        }
        match d.part {
            DioPart::Request => {
                let method = m.strip_prefix("method: ")?.trim().to_string();
                let url = d.url.take()?;
                d.part = DioPart::None;
                self.request(pid, t, &method, &url);
                None
            }
            DioPart::Response => {
                let code: u16 = m.strip_prefix("statusCode: ")?.trim().parse().ok()?;
                let url = d.url.take();
                d.part = DioPart::None;
                self.finish(pid, t, url, Some(code), None, None)
            }
            DioPart::Error => {
                // The line after the URL says why.
                let url = d.url.take()?;
                d.part = DioPart::None;
                let status = m.split("status code of ").nth(1).and_then(|s| s.split_whitespace().next()).and_then(|c| c.parse::<u16>().ok());
                let error = if status.is_some() { None } else { Some(m.to_string()) };
                self.finish(pid, t, Some(url), status, None, error)
            }
            DioPart::None => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(h: &mut HttpLog, lines: &[(i64, &str)]) -> Vec<Call> {
        lines.iter().filter_map(|(t, l)| h.feed(7, *t, l)).collect()
    }

    #[test]
    fn okhttp_basic_and_headers() {
        let mut h = HttpLog::default();
        let calls = feed(&mut h, &[
            (0, "--> POST https://api.demoshop.dev/cart/promo (17-byte body)"),
            (5, "--> GET https://api.demoshop.dev/cart?x=1"),
            (6, "Content-Type: application/json"),
            (7, "--> END GET"),
            (90, "<-- 200 OK https://api.demoshop.dev/cart?x=1 (85ms, 120-byte body)"),
            (140, "<-- 500 https://api.demoshop.dev/cart/promo (140ms)"),
            (150, "<-- END HTTP"),
        ]);
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].text(), "GET /cart → 200 (85 ms)");
        assert!(calls[0].ok());
        assert_eq!(calls[1].method, "POST");
        assert_eq!(calls[1].status, Some(500));
        assert!(!calls[1].ok());
        assert_eq!(calls[1].host(), "api.demoshop.dev");
        assert!(h.pending.is_empty());
    }

    #[test]
    fn okhttp_failure_without_url() {
        let mut h = HttpLog::default();
        let calls = feed(&mut h, &[
            (0, "--> GET https://api.demoshop.dev/products"),
            (3000, "<-- HTTP FAILED: java.net.SocketTimeoutException: timeout"),
        ]);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].url, "https://api.demoshop.dev/products");
        assert_eq!(calls[0].ms, Some(3000));
        assert_eq!(calls[0].text(), "GET /products → failed: java.net.SocketTimeoutException: timeout (3.0 s)");
    }

    #[test]
    fn ktor_default_format() {
        let mut h = HttpLog::default();
        let calls = feed(&mut h, &[
            (0, "REQUEST: https://ktor.io/api/user"),
            (0, "METHOD: HttpMethod(value=GET)"),
            (230, "RESPONSE: 404 Not Found"),
            (230, "METHOD: HttpMethod(value=GET)"),
            (230, "FROM: https://ktor.io/api/user"),
            (300, "REQUEST https://ktor.io/down failed with exception: java.io.IOException: boom"),
        ]);
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].text(), "GET /api/user → 404 (230 ms)");
        assert_eq!(calls[1].error.as_deref(), Some("java.io.IOException: boom"));
    }

    #[test]
    fn dio_log_interceptor() {
        let mut h = HttpLog::default();
        let calls = feed(&mut h, &[
            (0, "*** Request ***"),
            (0, "uri: https://api.x.dev/login"),
            (0, "method: POST"),
            (0, "responseType: ResponseType.json"),
            (410, "*** Response ***"),
            (410, "uri: https://api.x.dev/login"),
            (410, "statusCode: 200"),
            (500, "*** Request ***"),
            (500, "uri: https://api.x.dev/me"),
            (500, "method: GET"),
            (620, "*** DioException ***:"),
            (620, "uri: https://api.x.dev/me"),
            (620, "DioException [bad response]: This exception was thrown because the response has a status code of 401 and RequestOptions.validateStatus was configured to throw for this status code."),
        ]);
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].text(), "POST /login → 200 (410 ms)");
        assert_eq!(calls[1].status, Some(401));
        assert_eq!(calls[1].method, "GET");
    }

    #[test]
    fn ignores_other_lines() {
        let mut h = HttpLog::default();
        assert!(feed(&mut h, &[(0, "<-- not a call"), (0, "uri: https://x.dev"), (0, "statusCode: 200"), (0, "--> NOTAMETHOD https://x")]).is_empty());
    }
}
