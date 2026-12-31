use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

pub type Configuration = BTreeMap<String, String>;

pub const MAX_AUDIO_BYTES: u64 = 20 * 1024 * 1024;
pub const MAX_AUDIO_SECONDS: u64 = 120;

pub fn audio_attachment(mime: Option<&str>, filename: Option<&str>) -> bool {
    mime.is_some_and(|mime| mime.to_ascii_lowercase().starts_with("audio/"))
        || filename
            .and_then(|name| name.rsplit_once('.'))
            .is_some_and(|(_, ext)| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "aac" | "flac" | "m4a" | "mp3" | "oga" | "ogg" | "opus" | "wav" | "webm"
                )
            })
}

pub fn voice_prompt(text: &str, transcript: &str) -> String {
    let text = text.trim();
    let transcript = transcript.trim();
    if text.is_empty() {
        format!("Voice transcript:\n{transcript}")
    } else {
        format!("{text}\n\nVoice transcript:\n{transcript}")
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Gateway,
    Cron,
    Transcriber,
}

impl std::fmt::Display for Category {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Gateway => write!(f, "gateway"),
            Self::Cron => write!(f, "cron"),
            Self::Transcriber => write!(f, "transcriber"),
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub author: String,
    pub version: String,
    pub category: Category,
    pub description: String,
    pub permissions: Vec<String>,
    pub fields: Vec<Field>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorized_users: Option<String>,
    #[serde(default)]
    pub actions: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub action_args: BTreeSet<String>,
    #[serde(default)]
    pub skills: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Field {
    pub name: String,
    pub env: String,
    pub kind: FieldKind,
    #[serde(default)]
    pub required: bool,
    pub default: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    Secret,
    Ids,
    Text,
    ThreadLimit,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Host {
    Start {
        config: Configuration,
        action: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        audio_dir: Option<PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        args: Option<Map<String, Value>>,
    },
    Progress {
        id: u64,
        event: ProgressEvent,
    },
    Reply {
        id: u64,
        value: Option<Value>,
        error: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Queued,
    Running,
    Done,
    Failed,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProgressEvent {
    Thread {
        title: String,
    },
    Step {
        id: String,
        label: String,
        status: StepStatus,
    },
    Fallback {
        from: String,
        to: String,
    },
    /// A skill was learned or updated during the turn.
    Skill {
        name: String,
        verb: String,
    },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Worker {
    Request {
        id: u64,
        method: String,
        value: Value,
    },
    Log {
        message: String,
    },
    /// Periodic keepalive. The host ignores it; a send failure means the
    /// host is gone and the worker should exit.
    Heartbeat,
    Result {
        value: Value,
    },
    Error {
        message: String,
    },
}

pub async fn receive<T: for<'de> Deserialize<'de>>(
    reader: &mut (impl AsyncBufRead + Unpin),
) -> Result<Option<T>> {
    const MAX_MESSAGE: usize = 128 * 1024;
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return if line.is_empty() {
                Ok(None)
            } else {
                Ok(Some(serde_json::from_slice(&line)?))
            };
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let length = newline.map(|index| index + 1).unwrap_or(available.len());
        if line.len() + length > MAX_MESSAGE {
            bail!("Plugin message exceeds its size limit.");
        }
        line.extend_from_slice(&available[..length]);
        reader.consume(length);
        if newline.is_some() {
            return serde_json::from_slice(&line)
                .map(Some)
                .context("Invalid plugin protocol message");
        }
    }
}

pub async fn send<T: Serialize>(writer: &mut (impl AsyncWrite + Unpin), message: &T) -> Result<()> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    writer.write_all(&line).await?;
    writer.flush().await?;
    Ok(())
}
