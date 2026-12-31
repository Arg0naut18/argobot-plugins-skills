use std::{collections::BTreeSet, path::PathBuf, time::Duration};

use anyhow::{Context, Result, bail};
use argonaut_contract::{Configuration, Host, ProgressEvent, Worker, receive, send};
use serde_json::{Map, Value, json};
use tokio::io::{BufReader, Stdin, Stdout};
use tokio::sync::mpsc::UnboundedSender;

pub mod audio;
pub mod web_search;

pub struct Rpc {
    input: BufReader<Stdin>,
    output: Stdout,
    next: u64,
    audio_dir: Option<PathBuf>,
}

impl Rpc {
    pub async fn start() -> Result<(Self, Configuration, Option<String>)> {
        let (rpc, config, action, _) = Self::start_with_args().await?;
        Ok((rpc, config, action))
    }

    pub async fn start_with_args() -> Result<(
        Self,
        Configuration,
        Option<String>,
        Option<Map<String, Value>>,
    )> {
        let mut rpc = Self {
            input: BufReader::new(tokio::io::stdin()),
            output: tokio::io::stdout(),
            next: 0,
            audio_dir: None,
        };
        match receive(&mut rpc.input).await? {
            Some(Host::Start {
                config,
                action,
                args,
                audio_dir,
            }) => {
                rpc.audio_dir = audio_dir;
                Ok((rpc, config, action, args))
            }
            _ => bail!("Expected Argonaut plugin configuration"),
        }
    }

    pub async fn request(&mut self, method: &str, value: Value) -> Result<Value> {
        self.request_inner(method, value, None).await
    }

    pub async fn request_with_progress(
        &mut self,
        mut value: Value,
        progress: UnboundedSender<ProgressEvent>,
    ) -> Result<Value> {
        value["progress"] = json!(true);
        self.request_inner("reply", value, Some(progress)).await
    }

    async fn request_inner(
        &mut self,
        method: &str,
        value: Value,
        progress: Option<UnboundedSender<ProgressEvent>>,
    ) -> Result<Value> {
        self.next += 1;
        send(
            &mut self.output,
            &Worker::Request {
                id: self.next,
                method: method.to_owned(),
                value,
            },
        )
        .await?;
        loop {
            match receive(&mut self.input).await? {
                Some(Host::Progress { id, event }) if id == self.next && progress.is_some() => {
                    if let Some(sender) = &progress {
                        let _ = sender.send(event);
                    }
                }
                Some(Host::Reply { id, value, error }) if id == self.next => {
                    if let Some(error) = error {
                        bail!("{error}");
                    }
                    return Ok(value.unwrap_or_default());
                }
                _ => bail!("Plugin reply was missing or out of order"),
            }
        }
    }

    pub async fn reply(&mut self, session: String, event: String, text: &str) -> Result<String> {
        self.reply_from(session, event, text, None).await
    }

    pub async fn reply_from(
        &mut self,
        session: String,
        event: String,
        text: &str,
        author: Option<u64>,
    ) -> Result<String> {
        self.request(
            "reply",
            json!({"session":session,"event":event,"text":text,"author":author}),
        )
        .await?
        .as_str()
        .map(str::to_owned)
        .context("Missing conversation reply")
    }

    pub async fn log(&mut self, message: &str) -> Result<()> {
        send(
            &mut self.output,
            &Worker::Log {
                message: message.to_owned(),
            },
        )
        .await
    }

    /// Sends a keepalive. If the host has gone away the write fails, which
    /// lets a background heartbeat task know it is time to exit.
    pub async fn heartbeat(&mut self) -> Result<()> {
        send(&mut self.output, &Worker::Heartbeat).await
    }
}

pub async fn report(result: Result<Value>) -> Result<()> {
    let message = match result {
        Ok(value) => Worker::Result { value },
        Err(error) => Worker::Error {
            message: error.to_string(),
        },
    };
    send(&mut tokio::io::stdout(), &message).await
}

pub fn ids(config: &Configuration, name: &str) -> Result<BTreeSet<u64>> {
    config
        .get(name)
        .map(|value| {
            value
                .split(',')
                .map(|id| id.trim().parse().context("Invalid ID"))
                .collect()
        })
        .unwrap_or_else(|| Ok(BTreeSet::new()))
}

pub fn http() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(35))
        .build()?)
}

pub fn parts(input: &str, max_utf16: usize) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut units = 0;
    for (index, character) in input.char_indices() {
        if units + character.len_utf16() > max_utf16 {
            parts.push(&input[start..index]);
            start = index;
            units = 0;
        }
        units += character.len_utf16();
    }
    if start < input.len() {
        parts.push(&input[start..]);
    }
    parts
}
