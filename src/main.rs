mod feed;
mod server;
mod siri;

use std::{env, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use jiff::Timestamp;
use reqwest::Client;
use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
    time::{Instant, sleep},
};

use crate::feed::Store;

const DEFAULT_PORT: u16 = 3000;
/// The API accepts one request per minute.
const REQUEST_INTERVAL: Duration = Duration::from_secs(60);
const REFRESH_INTERVAL: Duration = Duration::from_secs(90);
const LINES_MAX_AGE: Duration = Duration::from_secs(60 * 60);
const SWEEP_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// Known to be accepted by the API (default of Node.js, used before the Rust port).
const USER_AGENT: &str = "node";

const BANNER: &str = r" ,----.,--------.,------.,---.        ,------.,--------. ,--.   ,--.                                      
'  .-./'--.  .--'|  .---'   .-',-----.|  .--. '--.  .--' |  |   `--',--,--,--. ,---. ,---.  ,---.  ,---.  
|  | .---.|  |   |  `--,`.  `-.'-----'|  '--'.'  |  |    |  |   ,--.|        || .-. | .-. || .-. :(  .-'  
'  '--'  ||  |   |  |`  .-'    |      |  |\  \   |  |    |  '--.|  ||  |  |  |' '-' ' '-' '\   --..-'  `) 
 `------' `--'   `--'   `-----'       `--' '--'  `--'    `-----'`--'`--`--`--' `---'.`-  /  `----'`----'  
                                                                                    `---'";

#[tokio::main]
async fn main() -> Result<()> {
    println!("{BANNER}");

    tokio::select! {
        result = run() => result,
        result = shutdown_signal() => result,
    }
}

async fn run() -> Result<()> {
    let port = match env::var("PORT") {
        Ok(port) => port.parse().with_context(|| format!("Invalid PORT '{port}'"))?,
        Err(_) => DEFAULT_PORT,
    };

    let store = Arc::new(Store::default());
    let listener = TcpListener::bind(("0.0.0.0", port)).await.with_context(|| format!("Unable to bind port {port}"))?;
    println!("|> Listening on :{port}");
    tokio::spawn(axum::serve(listener, server::router(store.clone())).into_future());

    let sweeper = store.clone();
    tokio::spawn(async move {
        loop {
            sleep(SWEEP_INTERVAL).await;
            sweeper.sweep(now());
        }
    });

    let client = Client::builder().user_agent(USER_AGENT).build()?;

    let mut lines = Vec::new();
    let mut lines_updated_at = Instant::now();

    loop {
        if lines.is_empty() || lines_updated_at.elapsed() >= LINES_MAX_AGE {
            println!("|> Updating monitored lines");

            match siri::fetch_monitored_lines(&client).await {
                Ok(monitored_lines) => {
                    lines = monitored_lines;
                    lines_updated_at = Instant::now();
                    println!("✓ {} lines to be monitored have been registered.", lines.len());
                }
                Err(error) => eprintln!("✘ Unable to update monitored lines: {error:#}"),
            }

            sleep(REQUEST_INTERVAL).await;
            continue;
        }

        println!("|> Updating entities");

        let started_at = Instant::now();
        match siri::fetch_estimated_timetable(&client, &lines).await.map(|frames| store.update(frames)) {
            Ok(count) => println!(
                "✓ Done updating {count} trip updates in {}ms, waiting for {}s.",
                started_at.elapsed().as_millis(),
                REFRESH_INTERVAL.as_secs()
            ),
            Err(error) => {
                eprintln!("✘ Unable to update entities, retrying in {}s: {error:#}", REFRESH_INTERVAL.as_secs())
            }
        }

        sleep(REFRESH_INTERVAL).await;
    }
}

/// Resolves on SIGINT or SIGTERM. Explicit handlers are needed as the process is PID 1 in its container.
async fn shutdown_signal() -> Result<()> {
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        _ = interrupt.recv() => {}
        _ = terminate.recv() => {}
    }
    Ok(())
}

/// Current Unix timestamp, in seconds.
pub fn now() -> i64 {
    Timestamp::now().as_second()
}
