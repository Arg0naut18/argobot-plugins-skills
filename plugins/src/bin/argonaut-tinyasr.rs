use std::{
    fs::File,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use argonaut_contract::{Configuration, MAX_AUDIO_SECONDS};
use argonaut_plugins::{Rpc, report};
use flate2::read::MultiGzDecoder;
use serde_json::{Value, json};
use tinyasr::{DEFAULT_BEAM, Files, Models, SAMPLE_RATE, Transcription};
use tokio::{io::AsyncReadExt, process::Command, time::timeout};

fn configured_path(config: &Configuration, key: &str, installed_file: &str) -> Result<PathBuf> {
    let path = if let Some(value) = config.get(key) {
        PathBuf::from(value)
    } else {
        std::env::current_exe()?
            .with_file_name("resources")
            .join(installed_file)
    };
    ensure!(path.is_absolute(), "TinyASR {key} must be an absolute path");
    ensure!(
        path.is_file(),
        "TinyASR {key} file is missing. Update the marketplace plugin or check your configured path."
    );
    Ok(path)
}

fn read_model(path: &Path) -> Result<Vec<u8>> {
    let mut file = BufReader::new(File::open(path)?);
    let input: Box<dyn Read> = if file.fill_buf()?.starts_with(&[0x1f, 0x8b]) {
        Box::new(MultiGzDecoder::new(file))
    } else {
        Box::new(file)
    };
    let limit = 128 * 1024 * 1024;
    let mut bytes = Vec::new();
    input.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(
        (1..=limit).contains(&(bytes.len() as u64)),
        "Invalid TinyASR model size"
    );
    Ok(bytes)
}

async fn decode(ffmpeg: &Path, input: &Path) -> Result<Option<Vec<f32>>> {
    let max_pcm_bytes = MAX_AUDIO_SECONDS * u64::from(SAMPLE_RATE) * 4;
    let mut decoder = Command::new(ffmpeg)
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-xerror",
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            "aac,flac,matroska,webm,mov,mp3,ogg,wav",
            "-i",
        ])
        .arg(input)
        .args([
            "-map", "0:a:0", "-vn", "-sn", "-dn", "-ac", "1", "-ar", "16000", "-f", "f32le",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("Starting FFmpeg")?;
    timeout(Duration::from_secs(30), async {
        let mut pcm = Vec::new();
        decoder
            .stdout
            .take()
            .context("FFmpeg output unavailable")?
            .take(max_pcm_bytes + 4)
            .read_to_end(&mut pcm)
            .await?;
        if pcm.len() as u64 > max_pcm_bytes {
            return Ok(None);
        }
        ensure!(
            decoder.wait().await?.success() && !pcm.is_empty() && pcm.len() % 4 == 0,
            "Could not decode the recording. Use WAV, MP3, Ogg/Opus, M4A, AAC, FLAC or WebM."
        );
        Ok(Some(
            pcm.chunks_exact(4)
                .map(|sample| f32::from_le_bytes([sample[0], sample[1], sample[2], sample[3]]))
                .map(|sample| {
                    if sample.is_finite() {
                        sample.clamp(-1.0, 1.0)
                    } else {
                        0.0
                    }
                })
                .collect(),
        ))
    })
    .await
    .context("FFmpeg decoding timed out")?
}

async fn run() -> Result<Value> {
    let (_, config, action, args) = Rpc::start_with_args().await?;
    ensure!(
        action.as_deref() == Some("transcribe"),
        "Expected a transcription request"
    );
    let path = args
        .as_ref()
        .and_then(|args| args.get("path"))
        .and_then(Value::as_str)
        .map(Path::new)
        .filter(|path| path.is_absolute())
        .context("Missing recording path")?;
    let ffmpeg_name = format!("ffmpeg{}", std::env::consts::EXE_SUFFIX);
    let ffmpeg = configured_path(&config, "ffmpeg", &ffmpeg_name)?;
    let model = configured_path(&config, "model", "model.tzf.gz")?;
    let vad = configured_path(&config, "vad", "silero_vad.onnx.gz")?;
    let Some(samples) = decode(&ffmpeg, path).await? else {
        return Ok(json!({"too_long": true}));
    };
    let model = read_model(&model).context("Reading the TinyASR speech model")?;
    let vad = read_model(&vad).context("Reading the Silero VAD model")?;
    let mut models = Models::load(Files {
        asr: &model,
        vad: &vad,
    })
    .map_err(anyhow::Error::msg)
    .context("Loading TinyASR models")?;
    let threads = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(4);
    models.set_threads(threads);
    let language = config.get("language").map_or("en", String::as_str).trim();
    let mut transcription = Transcription::new(&models, language, DEFAULT_BEAM)
        .map_err(anyhow::Error::msg)
        .context("Selecting the TinyASR language")?;
    transcription.push(&samples);
    transcription.finish();
    let mut text = String::new();
    for word in transcription.flatten() {
        if !text.is_empty() && !word.join {
            text.push(' ');
        }
        text.push_str(&word.text);
    }
    Ok(json!({"text": text}))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|argument| argument == "--license")
    {
        print!("{}", include_str!("../../../vendor/tinyasr/LICENSE"));
        return Ok(());
    }
    report(run().await.map_err(|error| anyhow::anyhow!("{error:#}"))).await
}
