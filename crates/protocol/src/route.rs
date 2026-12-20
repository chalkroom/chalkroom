//! Which route a link took, and when to look for a better one. Local only: nothing here is
//! on the wire, so it is not part of the wire fingerprint.
//!
//! A link "runs through a relay" when the candidate pair the browser selected has a TURN
//! relay address on either side. In a room that doesn't hide addresses that happens when no
//! other route worked at the moment the link was set up; the dialing side then restarts ICE
//! now and then (`DirectRetry`), and the browser moves to a direct route if one works. The
//! old route keeps carrying everything until the new one is checked, so a retry costs
//! nothing when it fails.

/// The route of a link's selected candidate pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// Straight between the two members (host, reflexive or peer-reflexive addresses).
    Direct,
    /// Through a TURN server on at least one side.
    Relayed,
}

/// The route of a pair, from the `candidateType` of its local and remote candidates.
pub fn route_of(local_type: &str, remote_type: &str) -> Route {
    if local_type == "relay" || remote_type == "relay" {
        Route::Relayed
    } else {
        Route::Direct
    }
}

/// One `candidate-pair` of a stats report, reduced to what choosing needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairStat {
    pub id: String,
    pub local_id: String,
    pub remote_id: String,
    /// Firefox marks the pair in use itself.
    pub selected: bool,
    pub nominated: bool,
    pub succeeded: bool,
}

/// The pair in use: the one the transport names (Chromium, Safari), else the one marked
/// selected (Firefox), else a nominated pair that succeeded.
pub fn selected_pair<'a>(transport_selected: Option<&str>, pairs: &'a [PairStat]) -> Option<&'a PairStat> {
    transport_selected
        .and_then(|id| pairs.iter().find(|p| p.id == id))
        .or_else(|| pairs.iter().find(|p| p.selected))
        .or_else(|| pairs.iter().find(|p| p.nominated && p.succeeded))
}

/// A relayed link waits this long before the first try for a direct route.
pub const FIRST_RETRY_MS: f64 = 45_000.0;
/// Each failed try doubles the wait, up to this.
pub const MAX_RETRY_MS: f64 = 600_000.0;
/// Tries per link before giving up (until the tab wakes from a pause or the network changes).
pub const MAX_TRIES: u32 = 5;

/// When the dialing side of a relayed link tries again for a direct route.
#[derive(Clone, Debug, PartialEq)]
pub struct DirectRetry {
    first_ms: f64,
    tries: u32,
    /// `None` while the link is direct or its route is unknown.
    next_at: Option<f64>,
}

impl Default for DirectRetry {
    fn default() -> Self {
        Self::new(FIRST_RETRY_MS)
    }
}

impl DirectRetry {
    pub fn new(first_ms: f64) -> Self {
        Self { first_ms, tries: 0, next_at: None }
    }

    /// The route as just measured.
    pub fn observe(&mut self, route: Route, now: f64) {
        match route {
            Route::Direct => {
                self.tries = 0;
                self.next_at = None;
            }
            Route::Relayed if self.next_at.is_none() => self.next_at = Some(now + self.wait()),
            Route::Relayed => {}
        }
    }

    /// Whether to restart ICE now.
    pub fn due(&self, now: f64) -> bool {
        self.tries < MAX_TRIES && self.next_at.is_some_and(|at| now >= at)
    }

    /// A restart was started.
    pub fn tried(&mut self, now: f64) {
        self.tries += 1;
        self.next_at = Some(now + self.wait());
    }

    /// Start over: the network may have changed.
    pub fn reset(&mut self) {
        self.tries = 0;
        self.next_at = None;
    }

    pub fn tries(&self) -> u32 {
        self.tries
    }

    fn wait(&self) -> f64 {
        (self.first_ms * 2f64.powi(self.tries.min(16) as i32)).min(MAX_RETRY_MS.max(self.first_ms))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(id: &str, selected: bool, nominated: bool, succeeded: bool) -> PairStat {
        PairStat { id: id.into(), local_id: format!("l{id}"), remote_id: format!("r{id}"), selected, nominated, succeeded }
    }

    #[test]
    fn test_relay_on_either_side_is_relayed() {
        assert_eq!(route_of("relay", "host"), Route::Relayed);
        assert_eq!(route_of("srflx", "relay"), Route::Relayed);
        assert_eq!(route_of("host", "srflx"), Route::Direct);
        assert_eq!(route_of("prflx", "host"), Route::Direct);
        assert_eq!(route_of("", ""), Route::Direct);
    }

    #[test]
    fn test_selected_pair_prefers_the_transports_choice() {
        let pairs = [pair("a", false, true, true), pair("b", true, true, true), pair("c", false, false, true)];
        assert_eq!(selected_pair(Some("c"), &pairs).unwrap().id, "c");
        assert_eq!(selected_pair(Some("gone"), &pairs).unwrap().id, "b");
        assert_eq!(selected_pair(None, &pairs).unwrap().id, "b");
        let pairs = [pair("a", false, true, false), pair("d", false, true, true)];
        assert_eq!(selected_pair(None, &pairs).unwrap().id, "d");
        assert_eq!(selected_pair(None, &[pair("a", false, false, true)]), None);
    }

    #[test]
    fn test_retry_waits_then_backs_off_and_gives_up() {
        let mut retry = DirectRetry::default();
        assert!(!retry.due(1e12));
        retry.observe(Route::Relayed, 0.0);
        assert!(!retry.due(FIRST_RETRY_MS - 1.0));
        assert!(retry.due(FIRST_RETRY_MS));
        // Seeing it relayed again doesn't push the try back.
        retry.observe(Route::Relayed, 30_000.0);
        assert!(retry.due(FIRST_RETRY_MS));
        retry.tried(FIRST_RETRY_MS);
        assert!(!retry.due(FIRST_RETRY_MS + 2.0 * FIRST_RETRY_MS - 1.0));
        assert!(retry.due(FIRST_RETRY_MS + 2.0 * FIRST_RETRY_MS));
        let mut now = 0.0;
        for _ in 1..MAX_TRIES {
            now += MAX_RETRY_MS;
            assert!(retry.due(now));
            retry.tried(now);
        }
        assert_eq!(retry.tries(), MAX_TRIES);
        assert!(!retry.due(now + 10.0 * MAX_RETRY_MS));
        retry.reset();
        retry.observe(Route::Relayed, now);
        assert!(retry.due(now + FIRST_RETRY_MS));
    }

    #[test]
    fn test_a_direct_route_ends_the_retries() {
        let mut retry = DirectRetry::new(1_000.0);
        retry.observe(Route::Relayed, 0.0);
        retry.tried(1_000.0);
        retry.observe(Route::Direct, 2_000.0);
        assert_eq!(retry.tries(), 0);
        assert!(!retry.due(1e12));
        // Relayed again later (the direct route died): the schedule starts over.
        retry.observe(Route::Relayed, 5_000.0);
        assert!(retry.due(6_000.0));
    }

    #[test]
    fn test_the_wait_never_exceeds_the_cap() {
        let mut retry = DirectRetry::default();
        retry.observe(Route::Relayed, 0.0);
        let mut now = 0.0;
        for _ in 0..MAX_TRIES - 1 {
            now += MAX_RETRY_MS;
            retry.tried(now);
            assert!(retry.due(now + MAX_RETRY_MS));
        }
    }
}
