use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

use rhd_ai_proxy::config::Config;
use rhd_ai_proxy::logging::{
    migrate_database, spawn_sse_prune_task, MigrateOutcome, DB_FILE_NAME,
};
use rhd_ai_proxy::proxy::{build_router, ProxyState};

#[derive(Parser)]
#[command(name = "rhd_ai_proxy")]
#[command(
    about = "OpenAI-compatible proxy that injects per-model extraBody, pipes streaming responses \
             and optionally serves a Decisions endpoint"
)]
#[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,

    /// Path to the proxy YAML config
    #[arg(long, required = true)]
    config: Option<PathBuf>,
}

#[derive(Subcommand)]
enum Command {
    /// Migrate a pre-v5 logging SQLite database to schema v5 in place
    Migrate {
        /// Logging directory (containing chats.sqlite3) or direct path to the .sqlite3 file
        path: PathBuf,
    },
}

fn init_tracing() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
}

fn format_mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let args = Args::parse();
    init_tracing();

    if let Some(Command::Migrate { path }) = args.command {
        match migrate_database(&path)? {
            MigrateOutcome::AlreadyCurrent { path } => {
                tracing::info!(
                    db = %path.display(),
                    "database is already at schema version 5; nothing to do"
                );
            }
            MigrateOutcome::Migrated(report) => {
                tracing::info!(
                    db = %report.path.display(),
                    old_version = report.old_version,
                    old_mib = format_args!("{:.1}", format_mib(report.old_bytes)),
                    new_mib = format_args!("{:.1}", format_mib(report.new_bytes)),
                    chats = report.chats,
                    requests = report.requests,
                    messages = report.messages,
                    decisions = report.decisions,
                    blobs = report.blobs,
                    pruned_sse = report.pruned_sse,
                    elapsed_secs = format_args!("{:.2}", report.elapsed.as_secs_f64()),
                    "migration to schema version 5 complete"
                );
            }
        }
        return Ok(());
    }

    let config_path = args.config.expect("--config required when running proxy");
    let config = Config::load(&config_path)?;

    let state = Arc::new(ProxyState::new(&config.proxy)?);
    if let Some(logging) = &config.proxy.logging {
        tracing::info!(
            db = %logging.path.join(DB_FILE_NAME).display(),
            "chat logging enabled"
        );
    }
    let prune_handle = state.logging_db().map(spawn_sse_prune_task);
    if let Some(rate_limit) = &config.proxy.rate_limit {
        tracing::info!(
            requests = rate_limit.requests,
            per_seconds = rate_limit.per_seconds,
            "rate limit enabled"
        );
    }
    if let Some(max_concurrent_requests) = config.proxy.max_concurrent_requests {
        tracing::info!(max_concurrent_requests, "concurrency limit enabled");
    }
    if let Some(decisions) = &config.proxy.decisions {
        tracing::info!(
            paths = ?decisions.paths,
            providers = decisions.providers.len(),
            "decisions endpoint enabled"
        );
    }
    let app = build_router(state);

    let addr = format!("127.0.0.1:{}", config.proxy.port);
    let listener = TcpListener::bind(&addr).await?;
    tracing::info!(
        %addr,
        target = %config.proxy.target.path,
        models = config.proxy.models.len(),
        "rhd_ai_proxy listening"
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    if let Some(handle) = prune_handle {
        handle.abort();
    }
    Ok(())
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    tracing::info!("shutdown signal received");
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid_and_parses_proxy_and_migrate_modes() {
        Args::command().debug_assert();

        let proxy = Args::try_parse_from(["rhd_ai_proxy", "--config", "proxy.yaml"]).unwrap();
        assert!(proxy.command.is_none());
        assert_eq!(proxy.config, Some(PathBuf::from("proxy.yaml")));

        let migrate = Args::try_parse_from(["rhd_ai_proxy", "migrate", "/tmp/logs"]).unwrap();
        assert!(migrate.config.is_none());
        assert!(matches!(
            migrate.command,
            Some(Command::Migrate { path }) if path == PathBuf::from("/tmp/logs")
        ));

        assert!(Args::try_parse_from(["rhd_ai_proxy"]).is_err());
    }
}
