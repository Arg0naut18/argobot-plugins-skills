use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use argonaut_contract::{MAX_AUDIO_BYTES, MAX_AUDIO_SECONDS};
use serde_json::json;
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;

use crate::Rpc;

pub fn check_limits(size: Option<u64>, seconds: Option<f64>) -> Result<()> {
    ensure!(
        size.is_none_or(|bytes| (1..=MAX_AUDIO_BYTES).contains(&bytes)),
        "Send a non-empty recording up to 20 MiB."
    );
    ensure!(
        seconds.is_none_or(|seconds| seconds.is_finite() && seconds <= MAX_AUDIO_SECONDS as f64),
        "Send a recording up to two minutes long."
    );
    Ok(())
}

impl Rpc {
    pub async fn audio_directory(&mut self, author: u64) -> Result<PathBuf> {
        let directory = self
            .audio_dir
            .clone()
            .context("Update Argonaut to enable voice input in this gateway.")?;
        self.request("audio_ready", json!({"author": author}))
            .await?;
        Ok(directory)
    }

    pub async fn transcribe(&mut self, author: u64, audio: &NamedTempFile) -> Result<String> {
        let filename = audio
            .path()
            .file_name()
            .and_then(|name| name.to_str())
            .context("Invalid staged audio file")?;
        self.request("transcribe", json!({"author": author, "file": filename}))
            .await?
            .as_str()
            .map(str::to_owned)
            .context("Missing transcript")
    }
}

pub async fn download(
    client: &reqwest::Client,
    url: reqwest::Url,
    directory: &Path,
) -> Result<NamedTempFile> {
    let mut response = client
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(reqwest::Error::without_url)
        .context("Could not download the recording.")?;
    check_limits(response.content_length(), None)?;
    let audio = tempfile::Builder::new()
        .prefix("clip-")
        .tempfile_in(directory)?;
    let mut output = tokio::fs::File::from_std(audio.reopen()?);
    let mut size = 0;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)
        .context("Could not download the recording.")?
    {
        size += chunk.len() as u64;
        check_limits(Some(size), None)?;
        output.write_all(&chunk).await?;
    }
    check_limits(Some(size), None)?;
    output.flush().await?;
    Ok(audio)
}
