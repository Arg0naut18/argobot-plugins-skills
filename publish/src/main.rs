//! Build every plugin in release mode and write a marketplace catalog
//! (index.json) plus one artifact per plugin. Cross-platform: uses only cargo,
//! the standard library, and sha2 — no shell utilities, no jq, no PowerShell.

use std::{
    collections::BTreeMap,
    env,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail};
use argonaut_contract::{Category, Manifest};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn target() -> String {
    format!("{}-{}", env::consts::OS, env::consts::ARCH)
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn asset_downloads(id: &str) -> Result<Option<BTreeMap<String, Vec<Value>>>> {
    let path = workspace().join("plugins/assets").join(format!("{id}.json"));
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("Reading {}", path.display()))
            .map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("Reading {}", path.display())),
    }
}

/// Locate cargo: `$CARGO`, then the ArgonautBuild GNU toolchain, then PATH.
fn cargo() -> Result<Command> {
    let mut cmd = Command::new(
        env::var_os("CARGO").unwrap_or_else(|| {
            let fallback = PathBuf::from(env::var_os("LOCALAPPDATA").unwrap_or_default())
                .join("ArgonautBuild/cargo/bin/cargo.exe");
            if fallback.is_file() {
                return fallback.into_os_string();
            }
            PathBuf::from("cargo").into_os_string()
        }),
    );
    cmd.current_dir(workspace());
    Ok(cmd)
}

fn out_dir() -> Result<PathBuf> {
    let mut args = env::args().skip(1);
    let dir = match args.next().as_deref() {
        Some("-o") | Some("--out") => args.next().context("Missing directory after -o")?,
        other => other.unwrap_or("dist").to_string(),
    };
    let dir = PathBuf::from(dir);
    Ok(if dir.is_absolute() {
        dir
    } else {
        workspace().join(dir)
    })
}

fn main() -> Result<()> {
    // 1. Build every plugin binary in release mode, including the feature-gated
    //    Discord gateway.
    let status = cargo()?
        .arg("build")
        .arg("--locked")
        .arg("--release")
        .args(["--features", "discord"])
        .status()?;
    if !status.success() {
        bail!("cargo build --release failed");
    }

    // 2. Discover manifests.
    let catalog_dir = workspace().join("plugins/catalog");
    let mut manifests: Vec<Manifest> = Vec::new();
    for entry in fs::read_dir(&catalog_dir).context("Reading plugins/catalog")? {
        let path = entry?.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        manifests.push(serde_json::from_str(&fs::read_to_string(&path)?)?);
    }
    manifests.sort_by(|a, b| a.id.cmp(&b.id));

    // 3. Hash each built binary and stage the artifact.
    let out = out_dir()?;
    fs::create_dir_all(&out)?;
    let suffix = env::consts::EXE_SUFFIX;
    let target = target();

    let mut plugins: Vec<Value> = Vec::new();
    let mut transcribers: Vec<Value> = Vec::new();
    for manifest in &manifests {
        let assets = asset_downloads(&manifest.id)?;
        let assets = match &assets {
            Some(platforms) => {
                let Some(assets) = platforms.get(&target) else {
                    eprintln!("Skipping {} without managed assets for {target}.", manifest.id);
                    continue;
                };
                Some(assets)
            }
            None => None,
        };
        let bin = workspace().join(format!(
            "target/release/argonaut-{}{suffix}",
            manifest.id
        ));
        let bytes = fs::read(&bin)
            .with_context(|| format!("Missing release binary {}", bin.display()))?;
        let hash = sha256(&bytes);
        let file = format!(
            "{}-{}-{}-{}{}",
            manifest.id,
            manifest.version,
            target,
            &hash[..12],
            suffix
        );
        fs::write(out.join(&file), &bytes)?;

        let mut targets = BTreeMap::new();
        let mut artifact = json!({"file": file, "sha256": hash});
        if let Some(assets) = assets {
            artifact["assets"] = json!(assets);
        }
        targets.insert(target.clone(), artifact);

        let mut entry = json!({
            "manifest": manifest,
            "reviews": [],
        });
        let target_field = if assets.is_some() { "managed_targets" } else { "targets" };
        entry[target_field] = json!(targets);
        match manifest.category {
            Category::Transcriber => transcribers.push(entry),
            _ => plugins.push(entry),
        }
    }

    let catalog = json!({"format": 1, "plugins": plugins, "transcribers": transcribers});
    fs::write(out.join("index.json"), serde_json::to_vec_pretty(&catalog)?)?;

    println!(
        "Wrote {}/index.json with {} plugin(s) for {}.",
        out.display(),
        plugins.len() + transcribers.len(),
        target
    );
    Ok(())
}
