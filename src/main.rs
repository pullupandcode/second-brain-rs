//! Binary entrypoint: generate configuration or build and serve the runtime.

mod cli;

use std::sync::Arc;

use anyhow::Context;
use second_brain_rs::{
    auth::build_authenticator,
    config::{ServerConfig, load_config},
    http::{AppState, build_router},
    mcp::SecondBrainHandler,
    observability::init_tracing,
    runtime::Runtime,
};

fn main() -> anyhow::Result<()> {
    match cli::parse(std::env::args().skip(1))? {
        cli::Command::Help => cli::help(),
        cli::Command::Generate {
            preset,
            interactive,
        } => cli::generate(preset, interactive),
        cli::Command::Serve(path) => {
            init_tracing();
            let config = load_config(&path).context("failed to load config")?;
            // Build and shut down the blocking exporter outside Tokio.
            let provider = config
                .otlp
                .as_ref()
                .map(second_brain_rs::observability::init_otlp)
                .transpose()?
                .flatten();
            let result = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(serve(config));
            if let Some(provider) = provider
                && provider.shutdown().is_err()
            {
                tracing::warn!("OTLP shutdown failed");
            }
            result
        }
    }
}

async fn serve(config: ServerConfig) -> anyhow::Result<()> {
    let listen = config.listen.clone();
    for warning in config.startup_warnings() {
        tracing::warn!(%warning, "configuration warning");
    }
    let authenticator =
        build_authenticator(&config).context("failed to initialize the authenticator")?;
    let config = Arc::new(config);
    let runtime = Runtime::create(Arc::clone(&config))
        .await
        .context("failed to build runtime")?;
    let handler = SecondBrainHandler::new(config.as_ref(), runtime);
    let state = AppState {
        config,
        authenticator,
        handler,
    };
    let app = build_router(state);

    let listener = tokio::net::TcpListener::bind(&listen)
        .await
        .with_context(|| format!("failed to bind {listen}"))?;
    tracing::info!(%listen, "second-brain-rs listening");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    .context("server error")?;
    Ok(())
}

// Cancel-safe: signal listeners hold no partially updated application state.
async fn shutdown_signal() {
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut listener) = signal(SignalKind::terminate()) {
            listener.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {},
        () = terminate => {},
    }
    tracing::info!("shutting down");
}
