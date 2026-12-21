# `select!` cancellation audit

Every `tokio::select!` site, what losing the race drops, and why
that is safe (or what bounds the damage). Re-audit when adding a
site: a branch future that is not cancel-safe must be pinned
outside the loop and polled by reference, never rebuilt per
iteration.

## `src/cli.rs` — shutdown coordinator (2 sites)

- First-signal race: `shutdown_signal()` vs `control_rx.recv()`.
  Losing `recv()` drops no message (`mpsc::Receiver::recv` is
  cancel-safe). Losing `shutdown_signal()` drops a signal stream;
  the second-signal race re-registers. A signal arriving in the
  microseconds between the two registrations can be missed, in
  which case the drain grace still force-exits — bounded, not a
  hang.
- Second-signal race: same pair; either firing forces exit.

## `src/cli.rs` — accept loop

`&mut graceful` (pinned oneshot receiver, polled by reference) vs
`listener.accept()`. Dropping a pending `accept()` loses no
connection: the socket stays in the listen backlog and the next
loop iteration accepts it. Accept errors back off 50 ms instead of
spinning or exiting.

## `src/cli.rs` — `shutdown_signal`

Ctrl-C vs SIGTERM streams. The loser is dropped after the winner
fires; the process is already shutting down.

## `src/cli.rs` — `run_server_with_drain`

Server future is pinned and polled by reference (`&mut server`),
so losing to the grace/force arms does not cancel it mid-poll; it
is dropped whole, which is the intended force-close. The grace arm
distinguishes a dropped sender (wait forever) from a fired one —
a dropped oneshot must never look like a signal. Same for `force`.

## `src/core/chat_core.rs` — stream pump

`byte_stream.next()` vs heartbeat sleep vs pinned gap deadline.

- `next()` on the upstream body stream: cancel-safe for the
  reqwest/hyper streams used here; a chunk is either delivered or
  still buffered by the transport.
- Heartbeat sleep is rebuilt each iteration on purpose: progress
  (a delivered chunk) restarts the keepalive cadence. It must
  never reset the gap deadline — that timer is pinned outside the
  loop and only re-armed on progress (`stream_gap_timer_tests`).
- The heartbeat arm awaits `send_downstream` inside the branch;
  while it runs, the gap deadline is not polled. The send is
  bounded by the disconnect grace, so the deadline can be delayed
  by at most that grace, never indefinitely.
- EOF is converted to a synthetic blank line inside the arm so the
  final event is flushed through the normal parser path exactly
  once (`eof_flushed`).

## Channels

No unbounded channels: the stream pump uses `mpsc::channel(32)`,
service control `mpsc::channel(2)`, and shutdown signalling uses
oneshots. Producers that can outrun consumers are bounded by
construction; a full pump channel applies backpressure to the
upstream read instead of buffering a whole response.
