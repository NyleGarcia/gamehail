//! The pages for OBS without an engine behind them, to look at while styling them: events from
//! stdin, one JSON object per line as `gamehaild events` prints them, until it ends.
//!
//! ```text
//! cargo run --example obs -- 47900 < events.jsonl
//! ```

use std::io;

use gamehail_control::{config::ObsConfig, events::EventBus, protocol::Event};
use gamehaild::obs::Pages;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let port = std::env::args().nth(1).map_or(Ok(0), |port| port.parse())?;
    let bus = EventBus::new();
    let cfg = ObsConfig {
        enabled: true,
        port,
        ..ObsConfig::default()
    };
    let pages = Pages::start(cfg, &bus)?;
    println!("http://127.0.0.1:{}/all", pages.port());
    for line in io::stdin().lines() {
        bus.publish(serde_json::from_str::<Event>(&line?)?);
    }
    Ok(())
}
