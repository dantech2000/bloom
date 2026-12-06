// SPDX-License-Identifier: AGPL-3.0-or-later
//! One state of the connection to the server for the whole app: online, or
//! offline with the reason in plain words and the time of the next try.
//!
//! A failed page request alone does not make the app offline: it starts a
//! quick probe (`GET /System/Info/Public`, short timeout), and the probe
//! decides. Offline, the app tries again with a backoff (5, 10, 30, then
//! every 60 seconds), at once on Retry and when the socket of the server
//! opens again. On recovery the current page loads again and the positions
//! of offline plays go to the server.
//!
//! A 401 is not offline; the sign-in handles it. A 500, 404 or 403 is an
//! answer of the server: it is there.
//!
//! A 503 can say when to try again: the `Retry-After` header of the server
//! or of a proxy is the wait before the next probe, in place of the
//! backoff. A Jellyfin server that starts answers 503 with no such header
//! and the text "Jellyfin Server is loading" (12.4.0, measured 2026-12-06:
//! about 2 seconds for a small library); the app says so and probes every
//! 2 seconds.

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

/// The probe waits this long for an answer.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// A page that failed while the state was checked loads again after a good
/// probe, but not more often than this: a page that fails every time would
/// load in a loop.
pub const AUTO_RELOAD_GAP: Duration = Duration::from_secs(30);

/// Why nothing of the server reached the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// The name of the server did not resolve.
    Dns,
    /// No connection could be made, or it broke.
    Connect,
    /// The server did not answer in time.
    Timeout,
    /// The secure connection could not be set up.
    Tls,
    /// A gateway in front of the server answered that the server is not
    /// there: 502, 503, 504, or Cloudflare's 520-527 and 530.
    Gateway(u16),
    /// The Jellyfin server answered that it is starting (its 503 "Jellyfin
    /// Server is loading").
    Starting,
    /// A 503 that says when to try again (`Retry-After`), in seconds.
    Later { secs: u32 },
}

/// The longest wait a `Retry-After` may ask for, and the shortest.
const RETRY_AFTER_MOST: u64 = 300;
const RETRY_AFTER_LEAST: u64 = 1;
/// A server that starts is asked again this often, for this many tries;
/// then the backoff of any offline server applies.
const STARTING_WAIT: Duration = Duration::from_secs(2);
const STARTING_TRIES: u32 = 30;
/// How the body of Jellyfin's 503 at startup begins.
const STARTING_TEXT: &str = "Jellyfin Server is loading";

/// The wait a `Retry-After` header asks for: a number of seconds, or a
/// date ("Sun, 06 Dec 2026 13:38:47 GMT") measured from `now`. Kept
/// between 1 second and 5 minutes; none for a value that is neither.
pub fn retry_after(value: &str, now: jiff::Timestamp) -> Option<Duration> {
    let value = value.trim();
    let secs = match value.parse::<u64>() {
        Ok(secs) => secs,
        Err(_) => {
            let at = jiff::fmt::rfc2822::parse(value).ok()?.timestamp();
            at.as_second().saturating_sub(now.as_second()).max(0) as u64
        }
    };
    Some(Duration::from_secs(secs.clamp(RETRY_AFTER_LEAST, RETRY_AFTER_MOST)))
}

/// The rule for an answer with an error status: the status, and for a 503
/// what it says about the next try (its `Retry-After` header, the start
/// of its body).
pub fn classify_answer(status: u16, retry: Option<&str>, body: &str, now: jiff::Timestamp) -> Verdict {
    if status != 503 {
        return classify_status(status);
    }
    if let Some(wait) = retry.and_then(|value| retry_after(value, now)) {
        return Verdict::Unreachable(Why::Later { secs: wait.as_secs() as u32 });
    }
    if body.trim_start().starts_with(STARTING_TEXT) {
        return Verdict::Unreachable(Why::Starting);
    }
    classify_status(status)
}

/// The verdict of an answer of the HTTP client with an error status
/// ([`classify_answer`]). Reads the start of the body of a 503.
pub fn classify_response(answer: &mut ureq::http::Response<ureq::Body>) -> Verdict {
    use std::io::Read;
    let status = answer.status().as_u16();
    if status != 503 {
        return classify_status(status);
    }
    let retry = answer.headers().get("retry-after").and_then(|value| value.to_str().ok()).map(str::to_string);
    let mut start = [0u8; 64];
    let read = answer.body_mut().as_reader().take(start.len() as u64).read(&mut start).unwrap_or(0);
    classify_answer(status, retry.as_deref(), &String::from_utf8_lossy(&start[..read]), jiff::Timestamp::now())
}

/// The wait before probe number `attempt` (from 0) while offline for this
/// reason: what the server asked for, a short wait while it starts, else
/// the backoff.
pub fn wait(why: Why, attempt: u32) -> Duration {
    match why {
        Why::Later { secs } => Duration::from_secs(secs as u64),
        Why::Starting if attempt < STARTING_TRIES => STARTING_WAIT,
        _ => backoff(attempt),
    }
}

/// What a failed request says about the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The server answered (a 500, 404, 403...): it is there.
    Answered,
    /// 401: the session is not valid. Not an offline matter.
    Unauthorized,
    /// Nothing of the server reached the app.
    Unreachable(Why),
}

/// The rule for a status code: which answers mean "the server is not
/// there".
pub fn classify_status(code: u16) -> Verdict {
    match code {
        401 => Verdict::Unauthorized,
        502..=504 | 520..=527 | 530 => Verdict::Unreachable(Why::Gateway(code)),
        _ => Verdict::Answered,
    }
}

/// The rule for an error of the HTTP client.
pub fn classify_ureq(err: &ureq::Error) -> Verdict {
    match err {
        ureq::Error::StatusCode(code) => classify_status(*code),
        ureq::Error::HostNotFound => Verdict::Unreachable(Why::Dns),
        // A body over the limit of the reader comes as an io error with
        // the client's own error in it: the server sent it, so it is there.
        ureq::Error::Io(err) if matches!(inner(err), Some(ureq::Error::BodyExceedsLimit(_))) => Verdict::Answered,
        // macOS reports a name that does not resolve as an io error:
        // "failed to lookup address information: nodename nor servname...".
        ureq::Error::Io(err) if err.to_string().contains("lookup") => Verdict::Unreachable(Why::Dns),
        ureq::Error::Timeout(_) => Verdict::Unreachable(Why::Timeout),
        ureq::Error::Tls(_) => Verdict::Unreachable(Why::Tls),
        ureq::Error::ConnectionFailed | ureq::Error::Io(_) => Verdict::Unreachable(Why::Connect),
        // A bad address, a body that is not JSON, too many redirects:
        // something answered.
        _ => Verdict::Answered,
    }
}

/// The error of the HTTP client inside an io error, when it put one there.
fn inner(err: &std::io::Error) -> Option<&ureq::Error> {
    err.get_ref()?.downcast_ref()
}

/// The verdict of a failed request, by the type of the error and not by
/// its text. A request of `jellyfin::Client` carries its verdict; an error
/// of the HTTP client or of a socket anywhere in the chain is read by the
/// rule above. Any other error did not come from the network ("not signed
/// in", an answer the app could not use): the server is not in doubt.
pub fn classify(err: &anyhow::Error) -> Verdict {
    for cause in err.chain() {
        if let Some(request) = cause.downcast_ref::<crate::jellyfin::RequestError>() {
            return request.verdict;
        }
        if let Some(client) = cause.downcast_ref::<ureq::Error>() {
            return classify_ureq(client);
        }
        if cause.is::<std::io::Error>() {
            return Verdict::Unreachable(Why::Connect);
        }
    }
    Verdict::Answered
}

/// The wait before retry number `attempt` (from 0) while offline.
pub fn backoff(attempt: u32) -> Duration {
    const STEPS: [u64; 4] = [5, 10, 30, 60];
    Duration::from_secs(STEPS[(attempt as usize).min(STEPS.len() - 1)])
}

/// The reason in plain words, for the page, the chip and the toast. The raw
/// error goes to the log, not here.
pub fn plain_words(why: Why) -> String {
    match why {
        Why::Dns => "The address of the server could not be found.".into(),
        Why::Connect => "No connection to the server could be made.".into(),
        Why::Timeout => "The server did not answer in time.".into(),
        Why::Tls => "The secure connection to the server could not be set up.".into(),
        Why::Gateway(530) => "The proxy in front of the server says it is unreachable (530).".into(),
        Why::Gateway(503) => "The server is not available at the moment (503).".into(),
        Why::Gateway(code) => format!("The proxy in front of the server got no answer from it ({code})."),
        Why::Starting => "The server is starting.".into(),
        Why::Later { .. } => "The server is not available at the moment (503).".into(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Online,
    /// A request failed; a probe decides.
    Checking,
    Offline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// A request of a page failed.
    RequestFailed(Verdict),
    /// The probe got an answer: the server is there.
    ProbeOk,
    ProbeFailed(Why),
    SocketOpened,
    SocketClosed,
    /// Retry, from the user or the debug channel: a probe now.
    Retry,
    /// Once a second while offline.
    Tick,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    None,
    /// Start a probe.
    Probe,
    WentOffline,
    Recovered,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub failures: u32,
    pub probes: u32,
    pub probes_failed: u32,
    pub went_offline: u32,
    pub recoveries: u32,
}

/// The state machine, with no app in it, so a test can drive it.
#[derive(Debug)]
pub struct Connection {
    pub state: State,
    /// The reason while checking or offline.
    pub why: Option<Why>,
    /// When the app went offline.
    pub since: Option<Instant>,
    /// When the next probe starts by itself; none while one runs.
    pub next_retry: Option<Instant>,
    pub probing: bool,
    /// Probes that failed in a row while offline; picks the backoff step.
    attempts: u32,
    pub counters: Counters,
}

impl Default for Connection {
    fn default() -> Self {
        Self {
            state: State::Online,
            why: None,
            since: None,
            next_retry: None,
            probing: false,
            attempts: 0,
            counters: Counters::default(),
        }
    }
}

impl Connection {
    pub fn is_offline(&self) -> bool {
        self.state == State::Offline
    }

    pub fn handle(&mut self, event: Event, now: Instant) -> Action {
        match (self.state, event) {
            (state, Event::RequestFailed(verdict)) => {
                self.counters.failures += 1;
                match (state, verdict) {
                    // One lost request does not flip the state; the probe does.
                    (State::Online, Verdict::Unreachable(why)) => {
                        self.state = State::Checking;
                        self.why = Some(why);
                        self.probe()
                    }
                    _ => Action::None,
                }
            }
            (state, Event::ProbeOk) => {
                self.probing = false;
                self.state = State::Online;
                self.why = None;
                self.since = None;
                self.next_retry = None;
                self.attempts = 0;
                if state == State::Offline {
                    self.counters.recoveries += 1;
                    Action::Recovered
                } else {
                    Action::None
                }
            }
            (State::Checking, Event::ProbeFailed(why)) => {
                self.probing = false;
                self.counters.probes_failed += 1;
                self.counters.went_offline += 1;
                self.go_offline(why, now);
                Action::WentOffline
            }
            (State::Offline, Event::ProbeFailed(why)) => {
                self.probing = false;
                self.counters.probes_failed += 1;
                self.why = Some(why);
                self.attempts += 1;
                self.next_retry = Some(now + wait(why, self.attempts));
                Action::None
            }
            // A probe of an earlier state.
            (State::Online, Event::ProbeFailed(_)) => {
                self.probing = false;
                Action::None
            }
            // The socket is lost: a probe tells whether the server is.
            (State::Online, Event::SocketClosed) => {
                self.state = State::Checking;
                self.probe()
            }
            (State::Offline, Event::SocketOpened) | (_, Event::Retry) => self.probe(),
            (State::Offline, Event::Tick) => match self.next_retry {
                Some(at) if at <= now => self.probe(),
                _ => Action::None,
            },
            _ => Action::None,
        }
    }

    /// Offline now, as if a probe failed: the debug channel forces it.
    pub fn force_offline(&mut self, now: Instant) {
        self.probing = false;
        self.counters.went_offline += 1;
        self.go_offline(Why::Connect, now);
    }

    fn go_offline(&mut self, why: Why, now: Instant) {
        self.state = State::Offline;
        self.why = Some(why);
        self.since = Some(now);
        self.attempts = 0;
        self.next_retry = Some(now + wait(why, 0));
    }

    fn probe(&mut self) -> Action {
        if self.probing {
            return Action::None;
        }
        self.probing = true;
        self.next_retry = None;
        self.counters.probes += 1;
        Action::Probe
    }

    /// Seconds until the next probe starts by itself, for the page.
    pub fn retry_in(&self, now: Instant) -> Option<u64> {
        self.next_retry
            .map(|at| at.saturating_duration_since(now).as_secs())
    }
}

/// Asks the server whether it is there, with a short wait. Any answer that
/// is not a gateway's "the origin is down" counts: a 500 or a 404 is still
/// the server, or something, at that address.
pub fn probe(base: &str, auth: &str) -> Result<(), Why> {
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(PROBE_TIMEOUT))
            .build(),
    );
    // An error status comes as an answer, so its headers can be read.
    let answer = agent
        .get(&format!("{base}/System/Info/Public"))
        .config()
        .http_status_as_error(false)
        .build()
        .header("Authorization", auth)
        .call();
    match answer {
        Ok(mut answer) => match classify_response(&mut answer) {
            Verdict::Unreachable(why) if answer.status().as_u16() >= 400 => {
                log::info!("probe of {base} failed: HTTP {} ({why:?})", answer.status().as_u16());
                Err(why)
            }
            _ => Ok(()),
        },
        Err(err) => match classify_ureq(&err) {
            Verdict::Unreachable(why) => {
                log::info!("probe of {base} failed: {err}");
                Err(why)
            }
            _ => Ok(()),
        },
    }
}

/// The state as the rest of the app reads it without the app: the image
/// loader may skip its fetches while this is true.
static OFFLINE: AtomicBool = AtomicBool::new(false);

pub fn is_offline() -> bool {
    OFFLINE.load(Ordering::Relaxed)
}

/// The app says what the state is now, for [`is_offline`].
pub fn set_offline(offline: bool) {
    OFFLINE.store(offline, Ordering::Relaxed);
}

/// The probes, numbered. The answer of a probe counts only while its
/// number is the current one: an older probe's answer is dropped, and so
/// is the answer of a probe of the session before a reset.
#[derive(Debug, Default)]
pub struct Probes {
    current: u64,
}

/// The number of one probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProbeId(u64);

impl Probes {
    /// A new probe: its number, which is the current one until the next.
    pub fn start(&mut self) -> ProbeId {
        self.current += 1;
        ProbeId(self.current)
    }

    pub fn is_current(&self, id: ProbeId) -> bool {
        id == ProbeId(self.current)
    }

    /// A new session: the probes before it are of no interest, also one
    /// that answers before the new session starts a probe of its own.
    pub fn reset(&mut self) {
        self.current += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> Instant {
        Instant::now()
    }

    #[test]
    fn gateway_answers_and_transport_errors_are_offline_the_rest_is_not() {
        for code in [502, 503, 504, 520, 521, 522, 523, 524, 525, 526, 527, 530] {
            assert_eq!(classify_status(code), Verdict::Unreachable(Why::Gateway(code)), "{code}");
        }
        for code in [200, 400, 403, 404, 500, 501, 505, 528, 529, 531] {
            assert_eq!(classify_status(code), Verdict::Answered, "{code}");
        }
        assert_eq!(classify_status(401), Verdict::Unauthorized);
        assert_eq!(classify_ureq(&ureq::Error::HostNotFound), Verdict::Unreachable(Why::Dns));
        assert_eq!(classify_ureq(&ureq::Error::ConnectionFailed), Verdict::Unreachable(Why::Connect));
        assert_eq!(
            classify_ureq(&ureq::Error::Io(std::io::Error::other("reset"))),
            Verdict::Unreachable(Why::Connect)
        );
        assert_eq!(
            classify_ureq(&ureq::Error::Io(std::io::Error::other(
                "failed to lookup address information: nodename nor servname provided"
            ))),
            Verdict::Unreachable(Why::Dns)
        );
        assert_eq!(
            classify_ureq(&ureq::Error::Timeout(ureq::Timeout::Global)),
            Verdict::Unreachable(Why::Timeout)
        );
        assert_eq!(classify_ureq(&ureq::Error::Tls("bad")), Verdict::Unreachable(Why::Tls));
        assert_eq!(classify_ureq(&ureq::Error::StatusCode(530)), Verdict::Unreachable(Why::Gateway(530)));
        assert_eq!(classify_ureq(&ureq::Error::StatusCode(500)), Verdict::Answered);
        assert_eq!(classify_ureq(&ureq::Error::BadUri("x".into())), Verdict::Answered);
    }

    /// The verdict comes from the type of the error, under any context a
    /// caller put on it; the text decides nothing.
    #[test]
    fn an_error_is_read_by_its_type_not_its_text() {
        use anyhow::Context as _;
        let err: anyhow::Error = crate::jellyfin::RequestError::new(
            Verdict::Unreachable(Why::Timeout),
            "timeout: global (/Items)".into(),
        )
        .into();
        assert_eq!(classify(&err), Verdict::Unreachable(Why::Timeout));
        assert_eq!(format!("{err:#}"), "timeout: global (/Items)");
        assert_eq!(classify(&err.context("load the page")), Verdict::Unreachable(Why::Timeout));
        // An error of the HTTP client a caller wrapped itself.
        let client = |err: ureq::Error| Err::<(), _>(err).context("bitrate test").unwrap_err();
        assert_eq!(classify(&client(ureq::Error::StatusCode(530))), Verdict::Unreachable(Why::Gateway(530)));
        assert_eq!(classify(&client(ureq::Error::StatusCode(401))), Verdict::Unauthorized);
        assert_eq!(classify(&client(ureq::Error::StatusCode(404))), Verdict::Answered);
        assert_eq!(classify(&client(ureq::Error::ConnectionFailed)), Verdict::Unreachable(Why::Connect));
        // A socket error with no HTTP client around it.
        let socket = anyhow::Error::from(std::io::Error::other("connection reset")).context("the socket");
        assert_eq!(classify(&socket), Verdict::Unreachable(Why::Connect));
        // An error that is not of the network starts no probe, whatever
        // its text says.
        assert_eq!(classify(&anyhow::anyhow!("not signed in")), Verdict::Answered);
        assert_eq!(classify(&anyhow::anyhow!("io: connection refused (/Items)")), Verdict::Answered);
        assert_eq!(classify(&anyhow::anyhow!("HTTP 530 at /Items")), Verdict::Answered);
    }

    /// An answer larger than the reader takes is an answer: the server is
    /// there, and no probe starts for it.
    #[test]
    fn a_body_over_the_limit_is_an_answer() {
        let over = ureq::Error::Io(std::io::Error::other(ureq::Error::BodyExceedsLimit(10)));
        assert_eq!(classify_ureq(&over), Verdict::Answered);
    }

    /// Finding 8 of the review: a probe of the session before a reset must
    /// not decide the state of the new session, whether it answers before
    /// the new session starts a probe or after.
    #[test]
    fn a_probe_of_the_session_before_is_dropped_before_and_after_a_new_probe() {
        let mut probes = Probes::default();
        let old = probes.start();
        assert!(probes.is_current(old));
        probes.reset();
        // The old probe answers before the new session probes.
        assert!(!probes.is_current(old), "the old probe still counts after the reset");
        // And after the new session started a probe of its own.
        let new = probes.start();
        assert!(!probes.is_current(old));
        assert!(probes.is_current(new));
        // A later probe makes the one before it stale as well.
        let later = probes.start();
        assert!(!probes.is_current(new));
        assert!(probes.is_current(later));
    }

    #[test]
    fn a_retry_after_is_seconds_or_a_date_and_stays_between_1_second_and_5_minutes() {
        let now: jiff::Timestamp = "2026-12-06T13:38:00Z".parse().unwrap();
        let secs = |value: &str| retry_after(value, now).map(|wait| wait.as_secs());
        assert_eq!(secs("5"), Some(5));
        assert_eq!(secs(" 120 "), Some(120));
        assert_eq!(secs("0"), Some(1), "no wait at all would be a loop");
        assert_eq!(secs("86400"), Some(300), "a day is too long to stay away");
        assert_eq!(secs("Sun, 06 Dec 2026 13:38:47 GMT"), Some(47));
        assert_eq!(secs("Sun, 06 Dec 2026 13:30:00 GMT"), Some(1), "a date that is over");
        assert_eq!(secs("Mon, 07 Dec 2026 13:38:00 GMT"), Some(300));
        assert_eq!(secs("soon"), None);
        assert_eq!(secs("-5"), None);
        assert_eq!(secs(""), None);
    }

    #[test]
    fn a_503_says_when_to_try_again_or_that_the_server_starts() {
        let now = jiff::Timestamp::now();
        let verdict = |status, retry, body| classify_answer(status, retry, body, now);
        assert_eq!(verdict(503, Some("7"), ""), Verdict::Unreachable(Why::Later { secs: 7 }));
        // The header counts before the text.
        assert_eq!(verdict(503, Some("7"), "Jellyfin Server is loading."), Verdict::Unreachable(Why::Later { secs: 7 }));
        assert_eq!(
            verdict(503, None, "Jellyfin Server is loading. Please try again shortly."),
            Verdict::Unreachable(Why::Starting)
        );
        // A header that says nothing leaves the rule of the status.
        assert_eq!(verdict(503, Some("soon"), "<html>"), Verdict::Unreachable(Why::Gateway(503)));
        assert_eq!(verdict(503, None, ""), Verdict::Unreachable(Why::Gateway(503)));
        // Only a 503: any other status keeps its rule, whatever it carries.
        assert_eq!(verdict(500, Some("7"), "Jellyfin Server is loading"), Verdict::Answered);
        assert_eq!(verdict(429, Some("7"), ""), Verdict::Answered);
        assert_eq!(verdict(401, Some("7"), ""), Verdict::Unauthorized);
        assert_eq!(verdict(502, Some("7"), ""), Verdict::Unreachable(Why::Gateway(502)));
    }

    #[test]
    fn the_wait_is_what_the_server_asked_for_and_short_while_it_starts() {
        assert_eq!(wait(Why::Later { secs: 42 }, 0).as_secs(), 42);
        assert_eq!(wait(Why::Later { secs: 42 }, 9).as_secs(), 42);
        assert_eq!(wait(Why::Starting, 0).as_secs(), 2);
        assert_eq!(wait(Why::Starting, 29).as_secs(), 2);
        // A server that "starts" for a minute is asked as any other one.
        assert_eq!(wait(Why::Starting, 30).as_secs(), 60);
        assert_eq!(wait(Why::Connect, 1).as_secs(), 10);
    }

    #[test]
    fn offline_the_next_probe_comes_when_the_server_asked_for_it() {
        let mut c = Connection::default();
        let t = now();
        c.handle(Event::RequestFailed(Verdict::Unreachable(Why::Starting)), t);
        assert_eq!(c.handle(Event::ProbeFailed(Why::Starting), t), Action::WentOffline);
        assert_eq!(c.retry_in(t), Some(2));
        assert_eq!(c.handle(Event::Tick, t + Duration::from_secs(1)), Action::None);
        assert_eq!(c.handle(Event::Tick, t + Duration::from_secs(2)), Action::Probe);
        // The next answer names a time: that time, not the backoff.
        let t2 = t + Duration::from_secs(3);
        c.handle(Event::ProbeFailed(Why::Later { secs: 20 }), t2);
        assert_eq!(c.retry_in(t2), Some(20));
        assert_eq!(c.handle(Event::Tick, t2 + Duration::from_secs(19)), Action::None);
        assert_eq!(c.handle(Event::Tick, t2 + Duration::from_secs(20)), Action::Probe);
        assert_eq!(c.handle(Event::ProbeOk, t2 + Duration::from_secs(21)), Action::Recovered);
    }

    #[test]
    fn the_backoff_is_5_10_30_then_60() {
        let secs: Vec<u64> = (0..6).map(|n| backoff(n).as_secs()).collect();
        assert_eq!(secs, [5, 10, 30, 60, 60, 60]);
    }

    #[test]
    fn one_lost_request_starts_a_probe_and_a_good_probe_keeps_the_app_online() {
        let mut c = Connection::default();
        let t = now();
        assert_eq!(c.handle(Event::RequestFailed(Verdict::Unreachable(Why::Timeout)), t), Action::Probe);
        assert_eq!(c.state, State::Checking);
        // A second failure while the probe runs starts no second probe.
        assert_eq!(c.handle(Event::RequestFailed(Verdict::Unreachable(Why::Connect)), t), Action::None);
        assert_eq!(c.counters.probes, 1);
        assert_eq!(c.handle(Event::ProbeOk, t), Action::None);
        assert_eq!(c.state, State::Online);
        assert!(!c.is_offline());
        assert_eq!(c.counters.went_offline, 0);
    }

    #[test]
    fn an_answer_of_the_server_or_a_401_is_not_offline() {
        let mut c = Connection::default();
        assert_eq!(c.handle(Event::RequestFailed(Verdict::Answered), now()), Action::None);
        assert_eq!(c.handle(Event::RequestFailed(Verdict::Unauthorized), now()), Action::None);
        assert_eq!(c.state, State::Online);
        assert_eq!(c.counters.failures, 2);
    }

    #[test]
    fn a_failed_probe_goes_offline_with_the_reason_and_the_backoff() {
        let mut c = Connection::default();
        let t = now();
        c.handle(Event::RequestFailed(Verdict::Unreachable(Why::Gateway(530))), t);
        assert_eq!(c.handle(Event::ProbeFailed(Why::Gateway(530)), t), Action::WentOffline);
        assert!(c.is_offline());
        assert_eq!(c.why, Some(Why::Gateway(530)));
        assert_eq!(c.retry_in(t), Some(5));
        // Not before the time; at the time.
        assert_eq!(c.handle(Event::Tick, t + Duration::from_secs(4)), Action::None);
        assert_eq!(c.handle(Event::Tick, t + Duration::from_secs(5)), Action::Probe);
        assert_eq!(c.retry_in(t), None);
        let t2 = t + Duration::from_secs(6);
        assert_eq!(c.handle(Event::ProbeFailed(Why::Connect), t2), Action::None);
        assert_eq!(c.why, Some(Why::Connect));
        assert_eq!(c.retry_in(t2), Some(10));
        c.handle(Event::Tick, t2 + Duration::from_secs(10));
        let t3 = t2 + Duration::from_secs(11);
        c.handle(Event::ProbeFailed(Why::Connect), t3);
        assert_eq!(c.retry_in(t3), Some(30));
        c.handle(Event::Tick, t3 + Duration::from_secs(30));
        let t4 = t3 + Duration::from_secs(31);
        c.handle(Event::ProbeFailed(Why::Connect), t4);
        assert_eq!(c.retry_in(t4), Some(60));
        c.handle(Event::Tick, t4 + Duration::from_secs(60));
        let t5 = t4 + Duration::from_secs(61);
        c.handle(Event::ProbeFailed(Why::Connect), t5);
        assert_eq!(c.retry_in(t5), Some(60));
        assert_eq!(c.counters.probes, 5);
        assert_eq!(c.counters.probes_failed, 5);
    }

    #[test]
    fn retry_and_a_socket_that_opens_probe_at_once_and_a_good_probe_recovers() {
        let mut c = Connection::default();
        let t = now();
        c.handle(Event::RequestFailed(Verdict::Unreachable(Why::Connect)), t);
        c.handle(Event::ProbeFailed(Why::Connect), t);
        assert_eq!(c.handle(Event::Retry, t), Action::Probe);
        // One probe at a time.
        assert_eq!(c.handle(Event::Retry, t), Action::None);
        assert_eq!(c.handle(Event::SocketOpened, t), Action::None);
        assert_eq!(c.handle(Event::ProbeFailed(Why::Connect), t), Action::None);
        assert_eq!(c.handle(Event::SocketOpened, t), Action::Probe);
        assert_eq!(c.handle(Event::ProbeOk, t), Action::Recovered);
        assert_eq!(c.state, State::Online);
        assert_eq!(c.why, None);
        assert_eq!(c.retry_in(t), None);
        assert_eq!(c.counters.recoveries, 1);
        // Online again: a tick does nothing.
        assert_eq!(c.handle(Event::Tick, t + Duration::from_secs(100)), Action::None);
    }

    #[test]
    fn a_lost_socket_starts_a_probe_and_a_forced_offline_counts() {
        let mut c = Connection::default();
        let t = now();
        assert_eq!(c.handle(Event::SocketClosed, t), Action::Probe);
        assert_eq!(c.state, State::Checking);
        assert_eq!(c.handle(Event::ProbeOk, t), Action::None);
        assert_eq!(c.state, State::Online);
        c.force_offline(t);
        assert!(c.is_offline());
        assert_eq!(c.retry_in(t), Some(5));
        assert_eq!(c.counters.went_offline, 1);
    }
}
