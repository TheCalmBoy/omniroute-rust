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

/// Register the serve loop as the action consumer. Replaces any previous
/// registration (a re-exec'd process starts fresh; tests may re-register).
pub fn register() -> mpsc::Receiver<ServiceAction> {
    // Bounded: restart/stop are idempotent operator actions, a flood
    // of them must not queue without limit. Two slots cover the
    // drain-then-force second action.
    let (tx, rx) = mpsc::channel(2);
    *SENDER.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
    rx
}

/// Queue an action for the serve loop. Returns false when no serve loop is
/// registered (embedded router / tests), so the caller can answer honestly
/// instead of pretending the process is about to restart.
pub fn request(action: ServiceAction) -> bool {
    let sender = SENDER.lock().unwrap_or_else(|e| e.into_inner()).clone();
    match sender {
        Some(tx) => tx.try_send(action).is_ok(),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn request_reaches_registered_serve_loop() {
        let mut rx = register();
        assert!(request(ServiceAction::Restart));
        assert_eq!(rx.recv().await, Some(ServiceAction::Restart));
        assert!(request(ServiceAction::Stop));
        assert_eq!(rx.recv().await, Some(ServiceAction::Stop));
        drop(rx);
        assert!(!request(ServiceAction::Restart), "dropped receiver is not queued");
    }
}
