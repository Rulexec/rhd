# Phase 7: Connection-Loss Watchdog + Fail-Fast Supervisor

> Parent index: [`README.md`](README.md) · fixes review issue #1

## Overview

`ChatClient` never reconnects: when the WebSocket drops, the read loop ends,
pending requests fail, and all subscriptions die — while the plugin's
keep-alive loop keeps sleeping forever. The plugin becomes a **silent
zombie**: parked waiters never drain, tool calls are never answered, and the
process still looks healthy to any supervisor.

**Design (user decision, fail-fast):** no loops, no in-process recovery. When
a plugin's connection drops, the plugin **exits**; `rhd start` — which today
just waits for children sequentially — becomes a **fail-fast supervisor**:
the moment *any* child exits, it stops *all* remaining children and exits
nonzero. An exited child is an exceptional situation; the operator fixes the
cause and restarts the whole set (startup recovery then re-drives every
unfinished sub-chat call). This also upgrades the meaning of any plugin
crash: nothing limps along with a dead sibling.

Three parts:

1. **`rhd_chat_client`**: `ChatClient` gains a connection-lost signal —
   `wait_closed()` — plus a client-initiated `close()` (needed for
   deterministic tests and future graceful shutdown).
2. **`rhd_plugin_sub_chat`**: the keep-alive loop selects on `wait_closed()`;
   connection loss returns a new `PluginError::ConnectionLost` → process
   exits nonzero.
3. **`rhd_app`**: `rhd start` monitors children concurrently; first exit
   (any status) → report, kill the rest, exit with error. Ctrl+C behavior
   unchanged.

**Scope in:** `client.rs`, `plugin.rs` (+ `main.rs` trivially), `start.rs`,
tests in three crates, docs.
**Scope out:** transparent reconnect anywhere; adopting `wait_closed` in the
*other* plugins (each is a mechanical follow-up — see Notes); restart
policies/backoff in `rhd start` (deliberately rejected: fail-fast, not
respawn).

**Dependencies:** phases 1–6 landed (this phase changes lifecycle behavior
and relies on recovery being correct; it also extends the client test file
created in phase 5).

## Files to Modify

### 1. `packages/rhd_chat_client/src/client.rs`

**Two watch channels** created in `connect`, fields added to the struct
(`ChatClient` stays `Clone` — both watch types are `Clone`):

```rust
#[derive(Clone)]
pub struct ChatClient {
    write_tx: mpsc::UnboundedSender<String>,
    pending_requests: Arc<Mutex<HashMap<String, PendingSender>>>,
    subscriptions: Arc<Mutex<EventSubscriptions>>,
    _connection_task: Arc<JoinHandle<()>>,
    shutdown_tx: tokio::sync::watch::Sender<bool>,   // close() → read task
    closed_rx: tokio::sync::watch::Receiver<bool>,   // read task → waiters
}
```

**Restructure the read task** (`tokio::spawn` in `connect`) to select on the
shutdown signal and to mark closed on **every** exit path:

```rust
let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
let (closed_tx, closed_rx) = tokio::sync::watch::channel(false);

let read_task = tokio::spawn(async move {
    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => break,          // close() requested
            msg = read.next() => match msg {
                Some(Ok(Message::Text(text))) => {
                    Self::handle_incoming_message(&text, &pending_requests_read,
                                                  &subscriptions_read).await;
                }
                Some(Ok(_)) => {}                        // ping/pong/binary
                Some(Ok(Message::Close(_))) | None => break,
                Some(Err(_)) => break,                   // socket error
            },
        }
    }
    // EVERY exit path lands here: mark closed first (wait_closed waiters may
    // fire before pending requests are drained — fine, both are terminal).
    let _ = closed_tx.send(true);
    let mut pending = pending_requests_read.lock().await;
    for (_, sender) in pending.drain() {
        let _ = sender.send(Err(ClientError::ConnectionClosed));
    }
});
```

`tokio_tungstenite`'s `Stream::next` is cancel-safe for select use (it wraps
`futures_util::Stream`; poll-based, no lost messages on cancel).

**Public API** (bottom of the impl block, near the monitor methods):

```rust
/// Resolves when the underlying connection has ended — socket close, error,
/// or `close()`. Never resets; later callers resolve immediately.
pub async fn wait_closed(&self) {
    let mut rx = self.closed_rx.clone();
    while !*rx.borrow() {
        if rx.changed().await.is_err() {
            return; // sender dropped = connection task gone = closed
        }
    }
}

/// Initiate client-side shutdown. The read loop stops, pending requests fail
/// with ConnectionClosed, and wait_closed resolves. Idempotent; chiefly for
/// tests and graceful shutdown paths.
pub fn close(&self) {
    let _ = self.shutdown_tx.send(true);
}
```

### 2. `plugins/rhd_plugin_sub_chat/src/plugin.rs` (+ `main.rs`)

**Extract the keep-alive loop** into a named function (replaces the bare
`loop { sleep(60) }` at the end of `run_plugin`):

```rust
/// Keep the plugin alive until the connection drops. Connection loss is
/// terminal and operator-visible by design (fail-fast): this process exits,
/// `rhd start` stops the whole child set, and startup recovery re-drives
/// every unfinished sub-chat call when the set is restarted. There is
/// deliberately no in-process reconnect.
async fn keep_alive_until_closed(client: &ChatClient) -> PluginError {
    loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(60)) => {},
            _ = client.wait_closed() => {
                tracing::error!(
                    "connection to chat server lost — exiting for operator restart"
                );
                return PluginError::ConnectionLost;
            }
        }
    }
}
```

End of `run_plugin`:

```rust
tracing::info!("Plugin running in event-driven mode");
Err(keep_alive_until_closed(&client).await)
```

**Add the error variant**:

```rust
#[error("connection to chat server lost")]
ConnectionLost,
```

`main.rs` needs no change (`run_plugin`'s `Err` already propagates to a
nonzero process exit).

### 3. `packages/rhd_app/src/commands/start.rs`

Replace sequential `wait_for_all_children` (which also *blocks on the first
child*, so a later child's death goes unnoticed) with concurrent
first-exit-wins monitoring:

```rust
// children: Vec<(String, Child)> built as today
let (exit_tx, mut exit_rx) = tokio::sync::mpsc::unbounded_channel();
let (kill_tx, _) = tokio::sync::broadcast::channel::<bool>(1);

for (name, mut child) in children.drain(..) {
    let exit_tx = exit_tx.clone();
    let mut kill_rx = kill_tx.subscribe();
    tokio::spawn(async move {
        tokio::select! {
            // Child::wait is cancel-safe (tokio docs).
            status = child.wait() => { let _ = exit_tx.send((name, status)); }
            _ = kill_rx.recv() => { let _ = child.kill().await; }
        }
    });
}

tokio::select! {
    _ = ctrl_c() => {
        eprintln!("\nReceived Ctrl+C, shutting down...");
        let _ = kill_tx.send(true);
        // …await output tasks as today… ; Ok(())
    }
    Some((name, status)) = exit_rx.recv() => {
        eprintln!("[{}] exited with status: {} — stopping all children", name,
                  status.map(|s| s.to_string()).unwrap_or_else(|e| e.to_string()));
        let _ = kill_tx.send(true);
        // …await output tasks as today…
        Err(StartError::child_exited(name))   // nonzero process exit
    }
}
```

- **Any child exit is exceptional** — success status included (per the
  fail-fast decision); do not special-case `status.success()`.
- Introduce (or reuse) an error type in `commands/mod.rs`/`cli.rs` so `main`
  exits nonzero with a clear message; check how the CLI maps command errors
  while implementing and follow that pattern.
- Ctrl+C path: behavior unchanged (kill all, exit 0).
- Delete `wait_for_all_children` (superseded).

## Tests

**`packages/rhd_chat_client/tests/chat_monitor_test.rs`** (phase 5's file;
the chat server's per-connection tasks are *detached*, so aborting the server
does NOT close live sockets — use a fake peer for deterministic drops):

Add a tiny fake-peer helper (module-level in the test file):

```rust
/// Accept one WebSocket connection then drop it — a deterministic
/// server-side connection loss. Returns the bound ws:// URL.
async fn dropping_ws_peer() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let _ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        // dropping _ws closes the connection
    });
    format!("ws://{addr}/")
}
```

(`tokio-tungstenite` is already a dependency of the crate — server-side
`accept_async` needs no extra feature.)

1. **`wait_closed_fires_when_peer_drops`**: connect to `dropping_ws_peer()`,
   `timeout(WAIT, client.wait_closed())` resolves.
2. **`close_is_client_initiated_connection_loss`**: real in-memory server;
   connect; `client.close()`; assert `wait_closed` resolves **and** an
   in-flight request (e.g. `list_chats`) fails with `ConnectionClosed`.

**`plugins/rhd_plugin_sub_chat/tests/`** (new small file
`connection_watchdog_test.rs`, bare-server-free — the fake peer is enough):

3. **`keep_alive_returns_connection_lost_on_drop`**: connect a `ChatClient`
   to a fake dropping peer (copy the helper; the plugin crate already has
   `tokio`/`tokio-tungstenite` available — add the dev-dep if missing);
   assert `keep_alive_until_closed(&client).await` returns
   `PluginError::ConnectionLost` within `WAIT` (before the fix, the loop
   slept forever).

**`packages/rhd_app/tests/start_fail_fast_test.rs`** (first test suite of
the crate; requires refactoring the command body into a testable
`async fn run_start(config: StartConfig) -> Result<(), StartError>` —
`main`/CLI keep parsing and delegate):

4. **`first_child_exit_stops_the_set`**: config with children
   `["quick": ["sleep", "0.2"], "slow": ["sleep", "60"]]`; run
   `run_start`; assert it returns `Err` **within a few seconds** (if the
   supervisor still waited for all children, the 60 s child would hold it —
   the timeout IS the kill assertion) and the error names `quick`.
5. **`successful_child_exit_is_also_fail_fast`**: same shape with
   `["true"]` as the first child — exit 0 must still stop the set.

Run: `cargo test -p rhd_chat_client -p rhd_plugin_sub_chat -p rhd_app`.

## Implementation Notes

1. **Why fail-fast rather than respawn** (user decision): an exited plugin
   is a bug or a dead server — either way the operator wants the whole set
   down and the cause fixed, not partial service limping with periodic
   restarts. Recovery correctness on restart is already proven (original
   milestone Phase 6/7 suites); this phase makes restarts *happen*.
2. **Other plugins should adopt `wait_closed` later**: until they do, a
   server death exits sub_chat (→ whole set stops via fail-fast), which
   covers the dominant scenario; a *plugin-specific* disconnect (rare) would
   still zombie the older plugins. Note this as a follow-up in
   `plugins/README.md`; each plugin is a mechanical copy of the phase-2
   pattern + this keep-alive select.
3. **Closed-before-subscribed is fine**: `wait::Receiver` semantics mean
   `wait_closed` resolves immediately if the connection already ended —
   late subscribers are covered.
4. **`close()` is not used by the plugin binary** — it exists for tests and
   future graceful shutdown; document it as such on the method.
5. **Watchdog vs. the 60 s sleep cadence**: the select arm fires the moment
   the connection dies — the sleep interval is only a keep-alive artifact
   and does not delay detection.

## Documentation

- `plugins/rhd_plugin_sub_chat/README.md` — Error Handling: connection loss
  exits the plugin; supervisor semantics; restart triggers recovery.
- `plugins/README.md` — add the `wait_closed` fail-fast pattern as the
  recommended keep-alive loop for plugins (with the follow-up note).
- `memory/features/cli.md` — `rhd start`: fail-fast supervision semantics
  (any child exit stops the set, nonzero exit).
- `memory/development.md` — new pattern entry: "Plugins Exit on Connection
  Loss" (watchdog + fail-fast rationale), pointing at this phase.
- Plans README ([`README.md`](README.md)) decision #1 is updated by this
  phase's landing (see its corrected wording).

## Dependencies

- **Requires:** phase 5 (client test file + dev-deps); conceptually builds
  on recovery correctness (original milestone) — no code dependency on
  phases 1–6 beyond that.
- **Blocks:** nothing — final phase of this plan set.
