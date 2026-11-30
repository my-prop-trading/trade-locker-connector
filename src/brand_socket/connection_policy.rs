//! What to do after the Brand Socket closes, following the reconnect decision table in AGENTS.md,
//! section 3, of TradeLocker/brand-socket-api-docs.

use serde_derive::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Payload of the Socket.IO `connection` event: the handshake result and later statuses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectionStatus {
    /// `ok` or `error`.
    pub status: String,
    /// Machine-readable result, e.g. `connected`, `shutdown`, `badRequest.invalidApiKey`.
    pub code: String,
    /// Human-readable detail; never parsed.
    #[serde(default)]
    pub message: String,
}

impl ConnectionStatus {
    pub fn is_connected(&self) -> bool {
        self.code == "connected"
    }
}

/// Why the client stopped for good. The client does not reconnect after any of these.
#[derive(Debug, Clone, PartialEq)]
pub enum BrandSocketStopReason {
    /// `disconnected`: another connection holds our key, or TradeLocker closed us on purpose.
    Replaced(ConnectionStatus),
    /// A handshake error (`badRequest*`, `forbidden*`, `unauthorized*`): retrying the same request
    /// cannot help, the configuration has to change.
    Rejected(ConnectionStatus),
    /// [`super::api_client::BrandSocketApiClient::disconnect`] was called.
    Requested,
}

impl std::fmt::Display for BrandSocketStopReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BrandSocketStopReason::Replaced(status) => {
                write!(f, "replaced: {} ({})", status.code, status.message)
            }
            BrandSocketStopReason::Rejected(status) => {
                write!(f, "rejected: {} ({})", status.code, status.message)
            }
            BrandSocketStopReason::Requested => f.write_str("disconnect requested"),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum AfterClose {
    /// A deploy (`shutdown`): a new pod is already serving.
    ReconnectSoon,
    /// Anything that may pass on its own: retry with exponential backoff.
    ReconnectWithBackoff,
    Stop(BrandSocketStopReason),
}

/// Decides from the last `connection` status received before the socket closed.
pub fn after_close(last_status: Option<&ConnectionStatus>) -> AfterClose {
    let Some(status) = last_status else {
        return AfterClose::ReconnectWithBackoff;
    };

    let code = status.code.as_str();

    if code == "shutdown" {
        return AfterClose::ReconnectSoon;
    }

    if code == "disconnected" {
        return AfterClose::Stop(BrandSocketStopReason::Replaced(status.clone()));
    }

    let is_handshake_error = ["badRequest", "forbidden", "unauthorized"]
        .iter()
        .any(|prefix| code == *prefix || code.starts_with(&format!("{prefix}.")));

    if is_handshake_error {
        return AfterClose::Stop(BrandSocketStopReason::Rejected(status.clone()));
    }

    // connected (closed later without a newer status), connectionError, conflict.*,
    // internalServer.*, unknown, and codes added later.
    AfterClose::ReconnectWithBackoff
}

const BACKOFF_START: Duration = Duration::from_secs(1);
const BACKOFF_CAP: Duration = Duration::from_secs(30);
const SHUTDOWN_DELAY_MIN: Duration = Duration::from_secs(1);
const SHUTDOWN_DELAY_MAX: Duration = Duration::from_secs(5);

/// TradeLocker allows 10 handshakes per 2 minutes per brand and type; we keep one in reserve.
const HANDSHAKE_LIMIT: usize = 9;
const HANDSHAKE_WINDOW: Duration = Duration::from_secs(120);

/// Delays between connection attempts.
pub struct ReconnectSchedule {
    failures: u32,
    handshakes: VecDeque<Instant>,
}

impl Default for ReconnectSchedule {
    fn default() -> Self {
        Self::new()
    }
}

impl ReconnectSchedule {
    pub fn new() -> Self {
        Self {
            failures: 0,
            handshakes: VecDeque::with_capacity(HANDSHAKE_LIMIT + 1),
        }
    }

    /// The connection reached `SyncEnd`: the next failure starts the backoff from the beginning.
    pub fn on_healthy(&mut self) {
        self.failures = 0;
    }

    pub fn on_handshake(&mut self, at: Instant) {
        self.handshakes.push_back(at);
        while self.handshakes.len() > HANDSHAKE_LIMIT {
            self.handshakes.pop_front();
        }
    }

    /// How long to wait before the next attempt. `jitter` is in `[0, 1)`.
    pub fn next_delay(&mut self, after: &AfterClose, now: Instant, jitter: f64) -> Duration {
        let delay = match after {
            AfterClose::ReconnectSoon => {
                SHUTDOWN_DELAY_MIN + (SHUTDOWN_DELAY_MAX - SHUTDOWN_DELAY_MIN).mul_f64(jitter)
            }
            AfterClose::ReconnectWithBackoff | AfterClose::Stop(_) => {
                let exponent = self.failures.min(5);
                self.failures = self.failures.saturating_add(1);
                let backoff = (BACKOFF_START * 2u32.pow(exponent)).min(BACKOFF_CAP);
                // Full backoff on the first half, jitter on the second, so attempts of
                // several instances do not line up.
                backoff.mul_f64(0.5 + jitter / 2.0)
            }
        };

        delay.max(self.rate_limit_wait(now))
    }

    /// Time until another handshake fits into the server's connection guard.
    fn rate_limit_wait(&self, now: Instant) -> Duration {
        if self.handshakes.len() < HANDSHAKE_LIMIT {
            return Duration::ZERO;
        }

        match self.handshakes.front() {
            Some(oldest) => (*oldest + HANDSHAKE_WINDOW).saturating_duration_since(now),
            None => Duration::ZERO,
        }
    }
}

/// Cheap jitter in `[0, 1)` without a random number generator dependency.
pub fn jitter() -> f64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos())
        .unwrap_or_default();

    f64::from(nanos % 1_000_000) / 1_000_000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(status: &str, code: &str) -> ConnectionStatus {
        ConnectionStatus {
            status: status.to_string(),
            code: code.to_string(),
            message: "message".to_string(),
        }
    }

    #[test]
    fn decision_table() {
        assert_eq!(after_close(None), AfterClose::ReconnectWithBackoff);
        assert_eq!(
            after_close(Some(&status("ok", "shutdown"))),
            AfterClose::ReconnectSoon
        );
        assert_eq!(
            after_close(Some(&status("ok", "connected"))),
            AfterClose::ReconnectWithBackoff
        );
        assert_eq!(
            after_close(Some(&status("error", "connectionError"))),
            AfterClose::ReconnectWithBackoff
        );
        assert_eq!(
            after_close(Some(&status("error", "conflict.bsa-LIVE-ACME"))),
            AfterClose::ReconnectWithBackoff
        );
        assert_eq!(
            after_close(Some(&status("error", "internalServer.pfix_conn_fail_ACME_LIVE"))),
            AfterClose::ReconnectWithBackoff
        );
        assert_eq!(
            after_close(Some(&status("error", "unknown"))),
            AfterClose::ReconnectWithBackoff
        );
    }

    #[test]
    fn replaced_and_handshake_errors_stop() {
        let replaced = status("ok", "disconnected");
        assert_eq!(
            after_close(Some(&replaced)),
            AfterClose::Stop(BrandSocketStopReason::Replaced(replaced.clone()))
        );

        for code in [
            "badRequest",
            "badRequest.invalidApiKey",
            "forbidden.brand-not-found",
            "forbidden.brandToken.cannotEstablishConnectionUsingRestrictedApiKey",
            "unauthorized.brandSocketDisabled",
        ] {
            let rejected = status("error", code);
            assert_eq!(
                after_close(Some(&rejected)),
                AfterClose::Stop(BrandSocketStopReason::Rejected(rejected.clone())),
                "{code}"
            );
        }
    }

    #[test]
    fn code_prefix_needs_a_dot() {
        assert_eq!(
            after_close(Some(&status("error", "forbiddenish"))),
            AfterClose::ReconnectWithBackoff
        );
    }

    #[test]
    fn backoff_doubles_up_to_the_cap_and_resets() {
        let mut schedule = ReconnectSchedule::new();
        let now = Instant::now();
        let after = AfterClose::ReconnectWithBackoff;

        let delays: Vec<u64> = (0..8)
            .map(|_| schedule.next_delay(&after, now, 0.999_999).as_secs())
            .collect();
        assert_eq!(delays, vec![0, 1, 3, 7, 15, 29, 29, 29]);

        schedule.on_healthy();
        assert_eq!(
            schedule.next_delay(&after, now, 0.0),
            Duration::from_millis(500)
        );
    }

    #[test]
    fn shutdown_waits_one_to_five_seconds() {
        let mut schedule = ReconnectSchedule::new();
        let now = Instant::now();

        assert_eq!(
            schedule.next_delay(&AfterClose::ReconnectSoon, now, 0.0),
            Duration::from_secs(1)
        );
        assert!(schedule.next_delay(&AfterClose::ReconnectSoon, now, 0.999) < Duration::from_secs(5));
    }

    #[test]
    fn handshake_guard_holds_the_tenth_attempt() {
        let mut schedule = ReconnectSchedule::new();
        let start = Instant::now();

        for second in 0..HANDSHAKE_LIMIT as u64 {
            schedule.on_handshake(start + Duration::from_secs(second));
        }

        let now = start + Duration::from_secs(20);
        assert_eq!(
            schedule.next_delay(&AfterClose::ReconnectSoon, now, 0.0),
            Duration::from_secs(100)
        );
    }

    #[test]
    fn jitter_is_in_range() {
        let value = jitter();
        assert!((0.0..1.0).contains(&value));
    }
}
