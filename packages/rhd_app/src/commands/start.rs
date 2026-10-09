//! Start command - spawns child processes from YAML config
//!
//! Fail-fast supervisor (sub-chats-improvements phase 7): children are
//! monitored concurrently and the moment *any* child exits — any status,
//! success included — every remaining child is stopped and the command
//! fails. An exited child is an exceptional situation; the operator fixes
//! the cause and restarts the whole set (plugins' startup recovery then
//! re-drives every unfinished sub-chat call). Ctrl+C keeps its old
//! behavior: kill all children, exit 0.

use serde::Deserialize;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::signal::ctrl_c;
use tokio::task::JoinHandle;

#[derive(Deserialize)]
pub struct StartConfig {
    pub children: Vec<ChildConfig>,
}

#[derive(Deserialize)]
pub struct ChildConfig {
    pub name: String,
    pub cmd: String,
    pub cwd: Option<String>,
    pub args: Option<Vec<String>>,
}

/// Errors that stop a `rhd start` run. The CLI propagates them so the
/// process exits nonzero with a clear message.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    /// A child exited — any status, success included. Fail-fast: every
    /// remaining child has already been stopped by the time this is
    /// returned; fix the cause and restart the whole set.
    #[error("child \"{name}\" exited ({status}) — stopped all remaining children (fail-fast)")]
    ChildExited {
        /// Config name of the child that exited first.
        name: String,
        /// How the child exited, rendered for the operator.
        status: String,
    },

    /// A child process could not be spawned.
    #[error("failed to spawn child \"{name}\": {source}")]
    Spawn {
        name: String,
        #[source]
        source: std::io::Error,
    },
}

/// Parse the config file and delegate to [`run_start`].
pub async fn execute(config_path: String) -> Result<(), Box<dyn std::error::Error>> {
    // Read and parse config
    let config_content = tokio::fs::read_to_string(&config_path).await?;
    let mut config: StartConfig = serde_yaml::from_str(&config_content)?;

    // Resolve config-relative `cwd` values up front so `run_start` needs no
    // knowledge of where the config file lived.
    let config_dir = Path::new(&config_path)
        .parent()
        .unwrap_or(Path::new("."))
        .to_path_buf();
    for child in &mut config.children {
        let resolved = resolve_cwd(&config_dir, child.cwd.as_deref());
        child.cwd = Some(resolved.to_string_lossy().into_owned());
    }

    run_start(config).await?;
    Ok(())
}

/// Run the configured child set under fail-fast supervision: spawn every
/// child with stdout/stderr forwarding, then monitor them concurrently.
/// The first child to exit (any status) is reported, stops all remaining
/// children, and fails the command; Ctrl+C kills the set and succeeds.
///
/// The command returns only after the children have been stopped and the
/// output-forwarding tasks have drained — a returned error implies no
/// child is left running.
pub async fn run_start(config: StartConfig) -> Result<(), StartError> {
    // Spawn all child processes
    let mut children: Vec<(String, Child)> = Vec::new();
    let mut output_tasks: Vec<JoinHandle<()>> = Vec::new();

    for child_config in config.children {
        let cwd = child_config
            .cwd
            .clone()
            .unwrap_or_else(|| ".".to_string());
        let args = child_config.args.unwrap_or_default();

        let mut child = Command::new(&child_config.cmd)
            .args(&args)
            .current_dir(&cwd)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|source| StartError::Spawn {
                name: child_config.name.clone(),
                source,
            })?;

        // Spawn stdout forwarding task
        if let Some(stdout) = child.stdout.take() {
            let name = child_config.name.clone();
            let task = tokio::spawn(async move {
                let reader = BufReader::new(stdout);
                let mut lines = reader.lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    println!("[{}] {}", name, line);
                }
            });
            output_tasks.push(task);
        }

        // Spawn stderr forwarding task
        if let Some(stderr) = child.stderr.take() {
            let name = child_config.name.clone();
            let task = tokio::spawn(async move {
                let reader = BufReader::new(stderr);
                let mut lines = reader.lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    eprintln!("[{}] {}", name, line);
                }
            });
            output_tasks.push(task);
        }

        children.push((child_config.name, child));
    }

    // Concurrent first-exit-wins monitoring: every child is waited on in
    // its own task; a kill broadcast cancels the remaining waits and reaps
    // those children.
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

    let outcome = tokio::select! {
        _ = ctrl_c() => {
            eprintln!("\nReceived Ctrl+C, shutting down...");
            let _ = kill_tx.send(true);
            Ok(())
        }
        Some((name, status)) = exit_rx.recv() => {
            // Any child exit is exceptional — success status included
            // (fail-fast decision); no special-casing of status.success().
            let status_display = match &status {
                Ok(s) => s.to_string(),
                Err(e) => e.to_string(),
            };
            eprintln!(
                "[{}] exited with status: {} — stopping all children (fail-fast)",
                name, status_display
            );
            let _ = kill_tx.send(true);
            Err(StartError::ChildExited {
                name,
                status: status_display,
            })
        }
    };

    // Wait for all output tasks to complete: the children are dead or
    // dying, their pipes close, and the forwarders drain what's left. This
    // is what guarantees no child outlives a returned error.
    for task in output_tasks {
        let _ = task.await;
    }

    outcome
}

fn resolve_cwd(config_dir: &Path, cwd: Option<&str>) -> PathBuf {
    match cwd {
        Some(cwd_str) => {
            let cwd_path = Path::new(cwd_str);
            if cwd_path.is_absolute() {
                cwd_path.to_path_buf()
            } else {
                config_dir.join(cwd_path)
            }
        }
        None => config_dir.to_path_buf(),
    }
}
