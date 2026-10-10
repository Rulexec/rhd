# Debugging Guide

## Debugging Mode

When tests fail after 2 iterations of fixing, enter debugging mode.

### Rules

1. Stop trying blind fixes
2. Add debug logs around the issue area
3. All debug prints MUST have prefix `DBG:`
4. Run tests, analyze output
5. When issue found and test fixed — search all `DBG:` in project and remove them

### Debug Log Format

- Rust: `eprintln!("DBG: <context> = {:?}", value);`
- TypeScript: `console.log("DBG: <context>", value);`

### Cleanup

After fix: `rg "DBG:"` to find and remove all debug prints.

## Timing-Sensitive Flakes

`eprintln!` prints change scheduling enough to MASK a race (the flaky `run_plugin_reports_mcp_status_state` passed 12/12 with prints, failed ~40% without). For suspected races/deadlocks:

1. Record events into an in-memory buffer instead — a temporary `static EVENTS: Mutex<Vec<(Instant, String)>>` module with `record(msg)` (~100ns, no I/O) — and have the test dump it only on failure.
2. Put records at every await boundary and lock acquisition in the suspect path; timestamps reconstruct the task interleaving.
3. A timeline that stops between two records brackets the stuck await exactly — that found the `ChatMonitor` read-guard deadlock (see "Never Hold a Lock Guard Across an Await" in [development.md](development.md)).
4. Remove the recorder module entirely once the fix lands.
