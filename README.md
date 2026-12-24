# ArgoBot Plugins & Skills

Marketplace for [Argonaut](https://github.com/Arg0naut18/argobot). Holds the plugin
source, built plugin artifacts, and skills, published as a catalog the app fetches at
runtime. No git submodules — this repo is fully self-contained.

## Layout

- `contract/` — the `argonaut-contract` protocol crate (single source of truth shared
  with the app).
- `plugins/catalog/*.json` — plugin manifests (gateway + cron plugins).
- `plugins/src/` — the plugin worker binaries.
- `skills/` — skill content (`<skill>/SKILL.md` + optional resources), one directory
  per skill.
- `scripts/publish.ps1` — builds release binaries and writes `dist/index.json`.

## Publishing

```powershell
./scripts/publish.ps1 -Out dist
```

This produces `dist/index.json` plus one executable per plugin per platform. Host the
`dist/` directory over HTTPS (GitHub Releases, Pages, or any static host) and point the
app at it:

```yaml
# config.yaml or environment
env:
  ARGONAUT_CATALOG: https://<host>/index.json
```

Then `argo plugins install <id>` and `argo plugins update <id>` fetch the built
artifacts with sha256 verification.

## Skills

Skills are published separately (see `argo skills pack`). Host the skills `index.json`
and set `ARGONAUT_SKILL_CATALOG` so `argo skills add <repo>` and `argo skills install`
work.

## Adding a plugin

1. Add its manifest to `plugins/catalog/<id>.json` and source to `plugins/src/bin/`.
2. Add the binary to `plugins/Cargo.toml`.
3. Run `./scripts/publish.ps1`.
