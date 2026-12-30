use std::io::IsTerminal as _;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Context;
use scrollrack_server::{App, Config};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tracing_subscriber::EnvFilter;

/// Hosts kill what's still running some time after SIGTERM, 10 seconds at the
/// least; stop by ourselves before that.
const STOP_TIMEOUT: Duration = Duration::from_secs(8);
/// Then how long work on blocking threads gets to end: an email given up on
/// may still be sending (up to its own 15 seconds), and the runtime would
/// otherwise wait for it.
const BLOCKING_TIMEOUT: Duration = Duration::from_secs(1);

fn main() -> ExitCode {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(std::io::stdout().is_terminal())
        .init();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            tracing::error!("can't start: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = runtime.block_on(run());
    runtime.shutdown_timeout(BLOCKING_TIMEOUT);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> anyhow::Result<()> {
    let config = Config::from_env()?;
    // From the start, so a stop while connecting isn't missed: as a
    // container's first process we get no default handling of signals.
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut stop = std::pin::pin!(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    });

    let app = tokio::select! {
        app = App::start(&config) => app?,
        () = &mut stop => return Ok(()),
    };
    let listener = TcpListener::bind(config.listen)
        .await
        .with_context(|| format!("can't listen on {}", config.listen))?;
    tracing::info!("listening on {}", listener.local_addr()?);

    let (finish, finished) = tokio::sync::oneshot::channel::<()>();
    let mut server = std::pin::pin!(app.serve(listener, async {
        let _ = finished.await;
    }));
    tokio::select! {
        result = &mut server => return Ok(result?),
        () = &mut stop => {}
    }
    tracing::info!("stopping");
    let _ = finish.send(());
    match tokio::time::timeout(STOP_TIMEOUT, server).await {
        Ok(result) => result?,
        Err(_) => tracing::warn!("gave up on requests still under way"),
    }
    Ok(())
}
