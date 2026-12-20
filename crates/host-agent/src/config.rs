//! Who may talk to chalkroom-host and how much. Pure and unit-tested.

use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct AgentConfig {
    /// The port in the Host header must match (blocks DNS-rebinding attacks).
    pub port: u16,
    /// Browser origins of chalkroom sites allowed to connect (built in at compile time).
    /// Empty: any site may try the pairing code, and the first one that pairs becomes the
    /// only site allowed until the app is closed (`AgentState::site_allowed`).
    pub allowed_origins: Vec<String>,
    /// Sockets that have not paired yet (any website could open one).
    pub max_unauthenticated: usize,
    pub pre_auth_timeout: Duration,
    pub ping_interval: Duration,
    /// No frame or pong for this long: the tab is gone; release everything.
    pub idle_timeout: Duration,
    pub max_frame_bytes: usize,
    pub max_events_per_frame: usize,
    pub messages_per_sec: f64,
    pub message_burst: f64,
    /// Answering a wrong code slowly makes guessing slower still.
    pub bad_code_delay: Duration,
    /// Serve `/__test/*` (only with the mock injector).
    pub test_api: bool,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            port: protocol::DEFAULT_AGENT_PORT,
            allowed_origins: Vec::new(),
            max_unauthenticated: 4,
            pre_auth_timeout: Duration::from_secs(5),
            ping_interval: Duration::from_secs(5),
            idle_timeout: Duration::from_secs(15),
            max_frame_bytes: 16 * 1024,
            max_events_per_frame: 64,
            messages_per_sec: 500.0,
            message_burst: 1000.0,
            bad_code_delay: Duration::from_secs(1),
            test_api: false,
        }
    }
}

/// Origins baked in at build time (`CHALKROOM_HOST_ORIGINS=https://a,https://b`).
pub fn built_in_origins() -> Vec<String> {
    normalize_origins(option_env!("CHALKROOM_HOST_ORIGINS").unwrap_or("").split(','))
}

pub fn normalize_origins<'a>(origins: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for origin in origins {
        let origin = origin.trim().trim_end_matches('/');
        if !origin.is_empty() && !out.iter().any(|o| o == origin) {
            out.push(origin.to_string());
        }
    }
    out
}

impl AgentConfig {
    /// Exact match against the allow-list; a missing or `null` Origin never passes.
    pub fn origin_allowed(&self, origin: Option<&str>) -> bool {
        origin
            .map(|o| o.trim_end_matches('/'))
            .filter(|o| !o.is_empty() && *o != "null")
            .is_some_and(|o| self.allowed_origins.iter().any(|a| a == o))
    }

    /// The web site behind an Origin header, when it may try to pair: on the allow-list
    /// when there is one, else `trusted` (the site that paired first) once there is one,
    /// else any web site. Never a missing, `null` or non-web origin.
    pub fn site(&self, origin: Option<&str>, trusted: Option<&str>) -> Option<String> {
        let site = origin.and_then(web_origin)?;
        let allowed = if !self.allowed_origins.is_empty() {
            self.allowed_origins.iter().any(|a| *a == site)
        } else {
            trusted.map_or(true, |t| t == site)
        };
        allowed.then_some(site)
    }

    pub fn host_allowed(&self, host: Option<&str>) -> bool {
        host.is_some_and(|h| h == format!("127.0.0.1:{}", self.port) || h == format!("localhost:{}", self.port))
    }
}

/// An Origin header as a browser sends it for a web page: exactly `http(s)://host[:port]`.
pub fn web_origin(origin: &str) -> Option<String> {
    origin_from_input(origin).filter(|o| o == origin && origin.contains("://"))
}

/// The origin (`scheme://host[:port]`) of a site address: a bare host name (https assumed),
/// a site address, or a whole link, whose path and fragment are dropped.
pub fn origin_from_input(input: &str) -> Option<String> {
    let input = input.trim();
    if input.is_empty() || input.chars().any(char::is_whitespace) {
        return None;
    }
    let (scheme, rest) = match input.split_once("://") {
        Some((scheme, rest)) => (scheme.to_ascii_lowercase(), rest),
        None => ("https".to_string(), input),
    };
    if scheme != "https" && scheme != "http" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("").to_ascii_lowercase();
    let valid_chars = authority.chars().all(|c| c.is_ascii_alphanumeric() || ".-:[]".contains(c));
    if authority.is_empty() || !valid_chars {
        return None;
    }
    // Host, and an optional port (IPv6 hosts are in brackets).
    let (host, port) = match authority.strip_prefix('[') {
        Some(v6) => {
            let (host, after) = v6.split_once(']')?;
            (host, after.strip_prefix(':'))
        }
        None => match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority.as_str(), None),
        },
    };
    let port_ok = port.map_or(true, |p| p.parse::<u16>().is_ok_and(|n| n > 0));
    (!host.is_empty() && port_ok).then(|| format!("{scheme}://{authority}"))
}

/// Simple token bucket.
#[derive(Debug)]
pub struct TokenBucket {
    tokens: f64,
    burst: f64,
    per_sec: f64,
    last: Instant,
}

impl TokenBucket {
    pub fn new(burst: f64, per_sec: f64, now: Instant) -> Self {
        Self { tokens: burst, burst, per_sec, last: now }
    }

    pub fn try_take(&mut self, now: Instant) -> bool {
        let elapsed = now.duration_since(self.last).as_secs_f64();
        self.last = now;
        self.tokens = (self.tokens + elapsed * self.per_sec).min(self.burst);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> AgentConfig {
        AgentConfig { port: 7448, allowed_origins: normalize_origins(["https://chat.example.com/", " "]), ..Default::default() }
    }

    #[test]
    fn test_origin_allow_list() {
        let cfg = cfg();
        assert_eq!(cfg.allowed_origins, vec!["https://chat.example.com"]);
        assert!(cfg.origin_allowed(Some("https://chat.example.com")));
        assert!(!cfg.origin_allowed(Some("https://chat.example.com.evil.io")));
        assert!(!cfg.origin_allowed(Some("http://chat.example.com")));
        assert!(!cfg.origin_allowed(Some("null")));
        assert!(!cfg.origin_allowed(None));
        assert!(!AgentConfig::default().origin_allowed(Some("https://chat.example.com")), "an empty list allows nobody");
    }

    #[test]
    fn test_without_a_list_the_first_site_that_pairs_is_the_only_one() {
        let open = AgentConfig::default();
        assert_eq!(open.site(Some("https://chat.example.com"), None).as_deref(), Some("https://chat.example.com"));
        assert_eq!(open.site(Some("http://127.0.0.1:3333"), None).as_deref(), Some("http://127.0.0.1:3333"));
        for bad in [None, Some("null"), Some(""), Some("chrome-extension://abcdef"), Some("file://"), Some("https://a.example/"), Some("chat.example.com")] {
            assert_eq!(open.site(bad, None), None, "{bad:?}");
        }
        let trusted = Some("https://chat.example.com");
        assert!(open.site(Some("https://chat.example.com"), trusted).is_some());
        assert_eq!(open.site(Some("https://evil.example"), trusted), None, "another site can't even try the code");
        // A built-in list is never widened by who pairs.
        let cfg = cfg();
        assert!(cfg.site(Some("https://chat.example.com"), None).is_some());
        assert_eq!(cfg.site(Some("https://other.example"), None), None);
    }

    #[test]
    fn test_host_header_must_be_loopback_on_our_port() {
        let cfg = cfg();
        assert!(cfg.host_allowed(Some("127.0.0.1:7448")));
        assert!(cfg.host_allowed(Some("localhost:7448")));
        assert!(!cfg.host_allowed(Some("127.0.0.1:7449")));
        assert!(!cfg.host_allowed(Some("evil.example:7448")), "DNS rebinding");
        assert!(!cfg.host_allowed(Some("127.0.0.1.nip.io:7448")));
        assert!(!cfg.host_allowed(None));
    }

    #[test]
    fn test_origins_from_what_people_type_or_paste() {
        assert_eq!(origin_from_input("https://chat.example.com/#room=abc&key=SECRET").as_deref(), Some("https://chat.example.com"));
        assert_eq!(origin_from_input("chat.example.com").as_deref(), Some("https://chat.example.com"));
        assert_eq!(origin_from_input(" HTTPS://Chat.Example.com/ ").as_deref(), Some("https://chat.example.com"));
        assert_eq!(origin_from_input("http://127.0.0.1:3333/x?y=1").as_deref(), Some("http://127.0.0.1:3333"));
        assert_eq!(origin_from_input("https://user.github.io/chalkroom/#room=x").as_deref(), Some("https://user.github.io"));
        assert_eq!(origin_from_input("https://[::1]:3333/").as_deref(), Some("https://[::1]:3333"));
        for bad in ["", "ftp://x.example", "https://", "https://a b", "https://evil@chat.example.com", "https://x:99999", "https://x:", "https://x:0"] {
            assert_eq!(origin_from_input(bad), None, "{bad}");
        }
    }

    #[test]
    fn test_token_bucket() {
        let now = Instant::now();
        let mut bucket = TokenBucket::new(2.0, 1.0, now);
        assert!(bucket.try_take(now));
        assert!(bucket.try_take(now));
        assert!(!bucket.try_take(now));
        assert!(bucket.try_take(now + Duration::from_secs(1)));
    }
}
