use anyhow::{Context, Result, ensure};
use reqwest::{Response, Url};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::Rpc;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Search {
    query: String,
    #[serde(default = "default_limit")]
    pub limit: u8,
}

fn default_limit() -> u8 {
    5
}

impl Search {
    pub fn query(&self) -> Result<&str> {
        let query = self.query.trim();
        ensure!(
            !query.is_empty() && query.chars().count() <= 400,
            "Provide a search query of 1 to 400 characters"
        );
        ensure!(
            (1..=10).contains(&self.limit),
            "Search limit must be 1 to 10"
        );
        Ok(query)
    }
}

pub async fn start(key_name: &str) -> Result<(Search, String)> {
    let (_rpc, mut config, action, args) = Rpc::start_with_args().await?;
    ensure!(action.as_deref() == Some("search"), "Unknown search action");
    let args = args
        .context("Web search requires an Argonaut version that passes plugin action arguments")?;
    let input = serde_json::from_value(Value::Object(args))
        .context("Provide args.query and an optional integer args.limit")?;
    let key = config
        .remove("token")
        .with_context(|| format!("Missing {key_name}"))?;
    Ok((input, key))
}

pub async fn read_response<T: DeserializeOwned>(
    mut response: Response,
    provider: &str,
) -> Result<T> {
    ensure!(
        response.status().is_success(),
        "{provider} returned {}",
        response.status()
    );
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        ensure!(
            body.len() + chunk.len() <= 1024 * 1024,
            "{provider} response is too large"
        );
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body)
        .with_context(|| format!("{provider} returned an invalid response"))
}

#[derive(Deserialize)]
pub struct WebResult {
    title: String,
    url: String,
    #[serde(default, alias = "description", alias = "content")]
    snippet: String,
}

fn excerpt(text: &str, limit: usize) -> String {
    text.chars()
        .filter(|character| !character.is_control())
        .take(limit)
        .collect()
}

pub fn results(rows: impl IntoIterator<Item = WebResult>, limit: u8) -> Result<Value> {
    let mut results = Vec::new();
    let mut size = 0;
    for row in rows {
        let Ok(url) = Url::parse(&row.url) else {
            continue;
        };
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.as_str().len() > 2048
        {
            continue;
        }
        let result = json!({
            "title": excerpt(&row.title, 200),
            "url": url.as_str(),
            "snippet": excerpt(&row.snippet, 450),
        });
        size += serde_json::to_vec(&result)?.len() + 1;
        if size > 14_000 {
            break;
        }
        results.push(result);
        if results.len() == usize::from(limit) {
            break;
        }
    }
    Ok(json!({"results": results}))
}
