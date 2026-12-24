use anyhow::{Context, Result, ensure};
use argonaut_plugins::{Rpc, http, report};
use reqwest::Url;
use serde_json::{Value, json};

fn id(value: &str) -> Result<&str> {
    ensure!(
        !value.is_empty()
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte)),
        "Invalid OpenMail ID"
    );
    Ok(value)
}

/// Accepts an inbox ID or an inbox address. An address is resolved to its
/// inbox ID through the OpenMail API so users can configure what they know.
async fn resolve_inbox(
    client: &reqwest::Client,
    token: &str,
    value: &str,
) -> Result<String> {
    if value.contains('@') {
        let mut url = Url::parse("https://api.openmail.sh/v1/inboxes")?;
        url.query_pairs_mut().append_pair("address", value);
        let list = get(client, token, url).await?;
        let rows = list["data"]
            .as_array()
            .context("OpenMail returned an invalid inbox list")?;
        let inbox = rows
            .first()
            .context("No OpenMail inbox matches the configured address")?;
        return id(
            inbox["id"]
                .as_str()
                .context("OpenMail inbox is missing its ID")?,
        )
        .map(str::to_owned);
    }
    id(value).map(str::to_owned)
}

async fn get(client: &reqwest::Client, token: &str, url: Url) -> Result<Value> {
    let mut response = client.get(url).bearer_auth(token).send().await?;
    ensure!(
        response.status().is_success(),
        "OpenMail returned {}",
        response.status()
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            bytes.len() + chunk.len() <= 4_000_000,
            "OpenMail response exceeds the thread size limit"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn excerpt(value: &Value, limit: usize) -> String {
    value
        .as_str()
        .unwrap_or_default()
        .chars()
        .take(limit)
        .collect()
}

async fn run() -> Result<Value> {
    let (_rpc, config, action) = Rpc::start().await?;
    ensure!(
        action.as_deref() == Some("read-unread"),
        "Unknown OpenMail action"
    );
    let token = config.get("token").context("Missing OpenMail API key")?;
    let limit = config
        .get("limit")
        .context("Missing thread limit")?
        .parse::<usize>()?;
    ensure!((1..=10).contains(&limit), "Invalid thread limit");
    let client = http()?;
    let inbox = resolve_inbox(
        &client,
        token,
        config
            .get("inbox")
            .context("Missing OpenMail inbox ID or address")?,
    )
    .await?;
    let url = Url::parse(&format!(
        "https://api.openmail.sh/v1/inboxes/{inbox}/threads?isRead=false&limit={limit}"
    ))?;
    let list = get(&client, token, url).await?;
    let rows = list["data"]
        .as_array()
        .context("OpenMail returned an invalid thread list")?;
    let mut threads = Vec::new();
    for row in rows.iter().take(limit) {
        let thread = id(row["id"]
            .as_str()
            .context("OpenMail returned a missing thread ID")?)?;
        let detail = get(
            &client,
            token,
            Url::parse(&format!(
                "https://api.openmail.sh/v1/threads/{thread}/messages"
            ))?,
        )
        .await?;
        ensure!(
            detail["inboxId"] == inbox,
            "OpenMail returned a thread for a different inbox"
        );
        let messages = detail["data"]
            .as_array()
            .context("OpenMail returned invalid thread messages")?;
        if let Some(message) = messages
            .iter()
            .rfind(|message| message["direction"] == "inbound")
        {
            threads.push(json!({
                "subject":excerpt(&row["subject"], 250), "sender":excerpt(&message["fromAddr"], 250),
                "received":excerpt(&message["createdAt"], 64), "excerpt":excerpt(&message["bodyText"], 900)
            }));
        }
    }
    Ok(
        json!({"total_unread_threads":list["total"],"scanned_threads":rows.len().min(limit),"threads":threads}),
    )
}

#[tokio::main]
async fn main() -> Result<()> {
    report(run().await).await
}
