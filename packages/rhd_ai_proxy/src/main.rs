use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

use rhd_ai_proxy::config::Config;
use rhd_ai_proxy::logging::DB_FILE_NAME;
use rhd_ai_proxy::proxy::{build_router, ProxyState};

#[derive(Parser)]
#[command(name = "rhd_ai_proxy")]
#[command(
    about = "OpenAI-compatible proxy that injects per-model extraBody, pipes streaming responses \
             and optionally serves a Decisions endpoint"
)]
struct Args {
    /// Path to the proxy YAML config
    #[arg(long)]
    config: PathBuf,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let args = Args::parse();
    let config = Config::load(&args.config)?;

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let state = Arc::new(ProxyState::new(&config.proxy)?);
    if let Some(logging) = &config.proxy.logging {
        tracing::info!(
            db = %logging.path.join(DB_FILE_NAME).display(),
            "chat logging enabled"
        );
    }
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
    Ok(())
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    tracing::info!("shutdown signal received");
}
