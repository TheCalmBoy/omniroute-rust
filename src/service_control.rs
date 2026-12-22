//! Dashboard-requested service actions (restart / stop), delivered to the
//! `serve` loop so they take the same graceful path as SIGTERM: stop
//! accepting, drain in-flight requests, flush persisted state, then exit
//! cleanly (stop) or re-exec this binary (restart).
//!
//! This replaces the old `std::process::abort()` restart, which relied on
//! a supervisor's restart-on-failure and therefore dumped core (SIGABRT)
//! on every dashboard Restart — system crash alerts, no drain, no flush,
//! and the Tauri shell counted it against its crash-restart cap.

use std::sync::Mutex;
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceAction {
    Restart,
    Stop,
}

static SENDER: Mutex<Option<mpsc::Sender<ServiceAction>>> = Mutex::new(None);
static STOP_TOKEN: Mutex<Option<String>> = Mutex::new(None);

pub fn set_stop_token(token: Option<String>) {
    *STOP_TOKEN.lock().unwrap_or_else(|e| e.into_inner()) =
        token.filter(|t| !t.is_empty());
}

pub fn verify_stop_token(candidate: &str) -> bool {
    if candidate.is_empty() {
        return false;
    }
    STOP_TOKEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_deref()
        .is_some_and(|token| crate::constant_time_eq(token, candidate))
}

/// Outcome of [`request`], so the dashboard can answer honestly instead of
/// pretending the process is about to restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestOutcome {
    Queued,
    /// No serve loop is registered (embedded router / tests), or it exited.
    Unavailable,
    /// An action is already queued; the first one wins.
    AlreadyPending,
}

/// Register the serve loop as the action consumer. Replaces any previous
/// registration (a re-exec'd process starts fresh; tests may re-register).
pub fn register() -> mpsc::Receiver<ServiceAction> {
    // Bounded at one: a second restart/stop queued behind the first is
    // meaningless, and an unbounded queue let a stuck serve loop pile up
    // stale actions.
    let (tx, rx) = mpsc::channel(1);
    *SENDER.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
    rx
}

/// Queue an action for the serve loop.
pub fn request(action: ServiceAction) -> RequestOutcome {
    let sender = SENDER.lock().unwrap_or_else(|e| e.into_inner()).clone();
    match sender {
        Some(tx) => match tx.try_send(action) {
            Ok(()) => RequestOutcome::Queued,
            Err(mpsc::error::TrySendError::Full(_)) => RequestOutcome::AlreadyPending,
            Err(mpsc::error::TrySendError::Closed(_)) => RequestOutcome::Unavailable,
        },
        None => RequestOutcome::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;


    #[test]
    fn stop_token_verifies_exactly() {
        set_stop_token(Some("token-value".to_string()));
        assert!(verify_stop_token("token-value"));
        assert!(!verify_stop_token("token"));
        assert!(!verify_stop_token(""));
        set_stop_token(None);
        assert!(!verify_stop_token("token-value"));
    }

    #[tokio::test]
    async fn request_reaches_registered_serve_loop() {
        let mut rx = register();
        assert_eq!(request(ServiceAction::Restart), RequestOutcome::Queued);
        assert_eq!(
            request(ServiceAction::Stop),
            RequestOutcome::AlreadyPending,
            "bounded at one: the first queued action wins"
        );
        assert_eq!(rx.recv().await, Some(ServiceAction::Restart));
        assert_eq!(request(ServiceAction::Stop), RequestOutcome::Queued);
        assert_eq!(rx.recv().await, Some(ServiceAction::Stop));
        drop(rx);
        assert_eq!(
            request(ServiceAction::Restart),
            RequestOutcome::Unavailable,
            "dropped receiver is not queued"
        );
    }
}
