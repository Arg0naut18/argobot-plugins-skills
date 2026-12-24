// A minimal cron plugin. Argonaut starts this binary with a JSON line on
// stdin containing the plugin's runtime configuration, then reads one JSON
// line back from stdout holding the result.
//
// The host sends:  {"type":"start","config":{...},"action":"greet"}
// We reply with:  {"type":"result","value":{...}}
//
// See the argonaut-contract crate for the full message protocol.

use anyhow::{Context, Result, bail};
use argonaut_plugins::{Rpc, report};
use serde_json::{Value, json};

async fn run() -> Result<Value> {
    // Start the RPC handshake: returns the runtime config and the requested action.
    let (_rpc, config, action) = Rpc::start().await?;

    // This plugin has a single action. Real plugins usually match on several.
    let action = action.context("Missing plugin action")?;
    if action != "greet" {
        bail!("Unknown action {action}");
    }

    // Read a configured field, falling back to its default.
    let name = config.get("name").map(String::as_str).unwrap_or("Argonaut");

    Ok(json!({ "message": format!("Hello, {name}!"), "source": "hello" }))
}

#[tokio::main]
async fn main() -> Result<()> {
    // report() writes the Worker::Result (or Worker::Error) line to stdout.
    report(run().await).await
}
