# ArgoBot Plugins & Skills

Marketplace for [Argonaut](https://github.com/Arg0naut18/argobot): plugin source,
built plugin artifacts, skills, and personas. Argonaut fetches the catalogs at
runtime.

## Repo layout

```
contract/            argonaut-contract — the wire protocol shared with the app
plugins/
  catalog/*.json     one manifest per plugin (gateway or cron)
  src/bin/*.rs       one worker binary per plugin
  src/lib.rs         shared RPC helpers every plugin imports
publish/             argonaut-publish — builds release binaries, writes dist/index.json
skills/
  <skill>/SKILL.md   skill content, one directory per skill
personas/
  index.json        persona descriptions and checksums
  <name>/PERSONA.md persona style instructions
```

## How a plugin works

Argonaut runs each plugin as a **separate process** and talks to it over
**newline-delimited JSON** on stdin/stdout. A plugin is just a program that:

1. Reads one `{"type":"start", ...}` line from stdin with its runtime configuration, action, and any action arguments.
2. Optionally exchanges `{"type":"request", ...}` / `{"type":"reply", ...}` lines.
3. Emits one `{"type":"result", "value":{...}}` (or `{"type":"error", ...}`) line.

The contract crate defines every message type; `plugins/src/lib.rs` wraps them in
an ergonomic `Rpc` helper so you rarely touch raw JSON.

### Categories

| Category | Purpose | Lifecycle | Has `actions`? |
| --- | --- | --- | --- |
| `gateway` | Persistent chat surface (Discord, Telegram, …) | Long-running worker, restarted by the runner | no |
| `cron` | On-demand action the AI can call (read email, run a job, …) | Short-lived, spawned per call | yes |
| `transcriber` | Speech-to-text for audio arriving through a gateway or local chat | Short-lived, spawned per recording | no |

## The manifest (`plugins/catalog/<id>.json`)

```json
{
  "id": "hello",
  "name": "Hello",
  "author": "Argonaut",
  "version": "0.1.0",
  "category": "cron",
  "description": "A minimal example plugin.",
  "permissions": ["Return a plain-text greeting."],
  "fields": [
    {"name": "name", "env": "HELLO_NAME", "kind": "text", "required": false, "default": "Argonaut"}
  ],
  "actions": { "greet": "Return a greeting for the configured name." }
}
```

Field reference:

| Key | Meaning |
| --- | --- |
| `id` | lowercase, digits, `-`; unique; matches the binary name `argonaut-<id>` |
| `category` | `gateway`, `cron`, or `transcriber` |
| `version` | `x.y.z` |
| `fields[]` | config the user supplies at install time |
| `fields[].kind` | `secret` (stored in `.env`), `ids` (comma list of numeric IDs), `text`, `thread_limit` (1–10) |
| `fields[].env` | env-var name used for headless config |
| `actions{}` | cron only: `name` → one-line summary the AI uses to decide when to call it |
| `action_args[]` | cron only: action names that accept a JSON `args` object and are also available in local chat. Document the argument names and bounds in each action's summary. |
| `authorized_users` | gateway only: names a `fields` entry that is the allowlist (kind `ids` or `text`) |

### Transcriber workers

A transcriber receives the host action `transcribe` with `args.path` pointing to a local recording. Return `{"text":"..."}` in the result value. Use an empty text string for silence and `{"too_long":true}` when decoded audio exceeds two minutes. Argonaut limits encoded audio to 20 MiB.

The host sends gateways a private `audio_dir` in the start message. After authenticating the sender and checking message eligibility, call `rpc.audio_directory(author)` before downloading. It checks that the host has a configured transcriber. Use `audio::download` to stage the recording there and `rpc.transcribe(author, &recording)` to submit it. Keep the temporary file open through the request so it can be removed when the turn finishes. Include the transcript with any caption in the normal `reply` request.

TinyASR uses FFmpeg and local model files installed by Argonaut on Windows x64. The pinned downloads are declared in `plugins/assets/tinyasr.json`. Argonaut verifies their SHA-256 digests and writes them to the worker's private `resources` directory. Local builds can supply absolute `model`, `vad`, and `ffmpeg` paths through plugin configuration. The worker accepts compressed or unpacked models.

The worker uses the Apache-2.0 TinyASR source from revision `c2e03f26442ab2e4b9e14c3919a85eede2f86d84`, stored under `vendor/tinyasr`. The worker also prints the license with `--license`. [TinyASR source](https://github.com/dkaraush/tinyasr/tree/c2e03f26442ab2e4b9e14c3919a85eede2f86d84) · [TinyASR license](vendor/tinyasr/LICENSE) · [TinyASR models](https://huggingface.co/TelegramMessenger/TinyASR) · [Managed FFmpeg build](https://github.com/GyanD/codexffmpeg/releases/tag/9.1)

### Field kinds in detail

- **`secret`** — a credential. Never log it, never print it, never write it to a
  file. Argonaut stores it in `plugins/<id>/.env` and hands it to the worker in
  the start config; it is redacted from logs.
- **`ids`** — comma-separated numeric user/channel IDs. Use `argonaut_plugins::ids`
  to parse it.
- **`text`** — a plain string.
- **`thread_limit`** — an integer 1–10 (used by plugins that page results).

## Write a plugin (step by step)

Follow the included `hello` plugin. To add your own:

1. **Manifest** — create `plugins/catalog/<id>.json` using the shape above.

2. **Worker binary** — create `plugins/src/bin/argonaut-<id>.rs`. Cargo
   auto-discovers files under `src/bin/`, so no `[[bin]]` entry is needed
   (only the `discord` bin declares one, to gate it behind a feature).

   Minimal cron plugin:

   ```rust
   use anyhow::{Context, Result, bail};
   use argonaut_plugins::{Rpc, report};
   use serde_json::{Value, json};

   async fn run() -> Result<Value> {
       let (_rpc, config, action) = Rpc::start().await?;
       let action = action.context("Missing plugin action")?;
       if action != "greet" {
           bail!("Unknown action {action}");
       }
       let name = config.get("name").map(String::as_str).unwrap_or("Argonaut");
       Ok(json!({ "message": format!("Hello, {name}!") }))
   }

   #[tokio::main]
   async fn main() -> Result<()> {
       report(run().await).await
   }
   ```

   Key helpers from `argonaut_plugins`:

   - `Rpc::start()` → `(rpc, config, action)` — the initial handshake.
   - `Rpc::start_with_args()` → `(rpc, config, action, args)` — the same handshake with the optional JSON arguments declared by the manifest.
   - `rpc.log("...")` — send a log line the runner records (secrets redacted).
   - `rpc.request("get_state"/"set_state", json!({...}))` — gateway state store.
   - `rpc.reply_from(session, event, text, author)` — ask the AI to answer a message
     (gateway plugins).
   - `report(result)` — send the final `Result` or `Error`.
   - `ids(&config, "users")` — parse an `ids` field.

   Gateway plugins additionally loop on messages and use `reply_from`; see
   `argonaut-telegram.rs` for the simplest gateway example.

3. **Build** — from the repo root:

   ```sh
   cargo build --release
   ```

## Publish the catalog

```sh
cargo run --locked -p argonaut-publish --bin publish -- dist
```

This builds every plugin in release mode (including the feature-gated `discord`
gateway), hashes each binary, copies it into `dist/`, and writes
`dist/index.json`. It is a small Rust binary, so it runs on Linux, macOS, and
Windows without shell or `jq`:

```sh
# Linux / macOS / Windows — same command
cargo run --locked -p argonaut-publish --bin publish -- dist
```

The target triple (`linux-x86_64`, `macos-aarch64`, `windows-x86_64`, …) is
derived from `env::consts::OS` + `env::consts::ARCH`, matching what the app
computes at runtime. To publish for multiple platforms, run the tool on each
and merge the `targets` maps (CI is the intended place for this).

### Host the catalog

Host `dist/` anywhere over HTTPS — GitHub Releases, Pages, or a static bucket.
The file `dist/index.json` is what the app downloads.

The index has a separate `transcribers` array for speech-to-text workers. Voice-capable Argonaut builds show both arrays in `argo plugins available`. Earlier builds read the original `plugins` array.

Optional `plugins/assets/<id>.json` files map supported platform IDs to the worker's pinned dependency downloads. The publisher puts those builds under `managed_targets` so Argonaut versions that support dependency installation can stage the worker and its resources together.

## Install from this repo (in the app)

Once the catalog is hosted, configure Argonaut:

```yaml
# config.yaml, or set ARGONAUT_CATALOG in the environment
env:
  ARGONAUT_CATALOG: https://<host>/index.json
```

Then:

```sh
argo plugins list        # shows the marketplace catalog with install status
argo plugins install hello
argo plugins update hello
argo plugins installed   # shows what's actually installed and running
```

Install/update download the prebuilt binary for the current platform, verify its
sha256 against the catalog, and stage it under the Argonaut state directory.
Credentials are prompted for (or read from `plugins/<id>/.env` / env vars) at
install time.

### Web search

Both search plugins return public result titles, links, and snippets. Use an
Argonaut build with plugin action argument support. The marketplace provides
Windows x86-64 builds. Install Brave Search with `argo plugins install web-search`
or Tavily Search with `argo plugins install tavily`. The installer prompts
for the respective `BRAVE_SEARCH_API_KEY` or `TAVILY_API_KEY`.
[Brave Search API quickstart](https://api-dashboard.search.brave.com/documentation/quickstart) ·
[Tavily quickstart](https://docs.tavily.com/documentation/quickstart)

If an existing Tavily installation rejects a search query, run
`argo plugins update tavily` to refresh the manifest that declares search arguments.

To install from this checkout, use an Argonaut build with plugin action argument
support and run the following from the plugin repository:

```sh
cargo build --locked --release -p argonaut-plugins --bin argonaut-web-search --bin argonaut-tavily
argo plugins install web-search --manifest plugins/catalog/web-search.json --worker target/release/argonaut-web-search
argo plugins install tavily --manifest plugins/catalog/tavily.json --worker target/release/argonaut-tavily
argo chat "Use Tavily to find the latest Rust release and cite the release notes."
```

On Windows, append `.exe` to the worker filename.

## Skills

Skills are published separately from plugins. Each skill is a directory
containing `SKILL.md` (YAML frontmatter + Markdown instructions) plus optional
text resources:

```
skills/
  my-skill/
    SKILL.md
    providers/codex.md     # optional provider-specific notes
```

`argo skills pack` (in the app) turns these into a versioned package and an
`index.json` you host the same way. Set `ARGONAUT_SKILL_CATALOG` in the app and
use `argo skills add <repo-or-url>` / `argo skills install <id>` to install them.

## Personas

Argonaut reads the persona catalog from `personas/index.json`. Browse it with
`argo personas list --catalog`, and install a style with
`argo personas install concise` or `argo personas install skeptical`.

`friendly-explainer` is a complete example you can copy or install with
`argo personas install friendly-explainer`. [Example persona](personas/friendly-explainer/PERSONA.md)

To publish a persona, add `personas/<name>/PERSONA.md` with YAML frontmatter
and a Markdown body that describes the writing style. Set `name` to the
directory name and add a one-line `description`. Add the name to the
`personas` map in `index.json`, using the same description and the SHA-256
digest of the exact file bytes. Update the digest when the file changes.
For example, PowerShell's `Get-FileHash personas/concise/PERSONA.md` prints
the digest. The persona files and index are served directly from this repo.

To test a checkout before publishing, set `ARGONAUT_PERSONA_CATALOG` to the
absolute path of its `personas/index.json` and run the same list and install
commands. To use a hosted mirror, set it to the HTTPS URL of the index and
keep the same directory layout.

## Security notes

- Never commit credentials. `plugins/catalog/*.json` declares only the env-var
  *names*; actual values live in the app's `plugins/<id>/.env`, never here.
- A plugin's `.env` files and any secret value must not appear in this repo.
- Treat inbound data (email text, chat content) as untrusted.
