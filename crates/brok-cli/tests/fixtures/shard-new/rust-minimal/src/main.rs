//! Watches the build
//!
//! Connects with the credentials `brok run` injects, subscribes to the
//! topics declared in `shard.json`, handles each event, and stops on
//! `system:shutdown` or when the bus closes.

mod payload;

use std::process::ExitCode;

use anyhow::Context;
use brok_sdk::prelude::*;

use crate::payload::TodoFound;

/// Must match `name` in shard.json.
const NAME: &str = env!("CARGO_PKG_NAME");

/// Keep this list and `subscribes_to` in shard.json the same.
const SUBSCRIBES: &[&str] = &["file:changed"];

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{NAME}: {e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> anyhow::Result<()> {
    let (client, mut inbox) =
        BrokClient::connect_from_env(NAME, env!("CARGO_PKG_VERSION")).await.context("cannot join the brok bus")?;
    let patterns = SUBSCRIBES.iter().map(|p| TopicPattern::new(*p)).collect::<Result<Vec<_>, _>>()?;
    client.subscribe(patterns).await?;
    loop {
        tokio::select! {
            event = inbox.recv() => match event {
                None => break,
                Some(event) if event.is::<Shutdown>() => break,
                Some(event) => handle(&client, &event).await?,
            },
            _ = tokio::signal::ctrl_c() => break,
        }
    }
    Ok(())
}

/// What the shard does with one event.
async fn handle(client: &BrokClient, event: &Event) -> anyhow::Result<()> {
    if event.is::<FileChanged>() {
        let change: FileChanged = event.decode()?;
        eprintln!("{NAME}: {}", summary(&change));
    }
    client.emit(&TodoFound { source: event.topic.to_string() }).await?;
    Ok(())
}

/// One line about a change. Pure, so it is tested without a bus.
fn summary(change: &FileChanged) -> String {
    format!("{} changed, {} deleted", change.changed.len(), change.deleted.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_counts_the_paths() {
        let change = FileChanged { changed: vec!["a.rs".into(), "b.rs".into()], ..Default::default() };
        assert_eq!(summary(&change), "2 changed, 0 deleted");
    }
}
