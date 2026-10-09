//! Fail-fast supervisor tests for `rhd start` (sub-chats-improvements
//! phase 7) — the crate's first test suite, enabled by the `run_start`
//! refactor.
//!
//! Any child exit — any status, success included — must stop the whole
//! remaining set and fail the command. The timeout bound doubles as the
//! kill assertion: a supervisor still waiting for all children would be
//! held by the 60 s child, so a prompt return proves both the fail-fast
//! exit AND that the long-lived child was actually stopped (`run_start`
//! returns only after the output forwarders drained, i.e. every child
//! pipe closed). Uses std/unix commands (`sleep`, `true`) available on
//! macOS/Linux.

use std::time::Duration;

use rhd_app::commands::start::{run_start, ChildConfig, StartConfig, StartError};
use tokio::time::timeout;

/// Bound well under the 60 s "slow" child; returning within it is the
/// proof that the supervisor did not wait for the whole set.
const WAIT: Duration = Duration::from_secs(5);

fn child(name: &str, cmd: &str, args: &[&str]) -> ChildConfig {
    ChildConfig {
        name: name.to_string(),
        cmd: cmd.to_string(),
        cwd: None,
        args: Some(args.iter().map(|s| s.to_string()).collect()),
    }
}

/// The first child's exit must stop the set and fail the command, naming
/// the child that exited.
#[tokio::test]
async fn first_child_exit_stops_the_set() {
    let config = StartConfig {
        children: vec![
            child("quick", "sleep", &["0.2"]),
            child("slow", "sleep", &["60"]),
        ],
    };

    let result = timeout(WAIT, run_start(config))
        .await
        .expect("run_start must return on the FIRST child exit — a sequential wait would be held by the 60 s child (this timeout IS the kill assertion)");

    let err = result.expect_err("first child exit must fail the command (fail-fast)");
    match &err {
        StartError::ChildExited { name, .. } => assert_eq!(name, "quick"),
        other => panic!("expected ChildExited, got: {other:?}"),
    }
    assert!(
        err.to_string().contains("quick"),
        "error message must name the exited child: {err}"
    );
}

/// A *successful* child exit (exit 0) is just as exceptional — the set
/// must still stop and the command still fail.
#[tokio::test]
async fn successful_child_exit_is_also_fail_fast() {
    let config = StartConfig {
        children: vec![child("ok", "true", &[]), child("slow", "sleep", &["60"])],
    };

    let result = timeout(WAIT, run_start(config))
        .await
        .expect("run_start must return even when the first exit is a success");

    let err = result.expect_err("successful child exit must also stop the set (fail-fast)");
    assert!(
        err.to_string().contains("ok"),
        "error message must name the exited child: {err}"
    );
}
