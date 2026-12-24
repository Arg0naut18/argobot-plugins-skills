[CmdletBinding()]
param(
    [string] $Out = "dist",
    [switch] $Publish
)

$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot | Split-Path -Parent

# Build every plugin binary (release) and write a catalog index.json.
# Produces: dist/index.json + dist/<plugin>-<version>-<os>-<arch>-<sha12>.exe
# The app consumes this via ARGONAUT_CATALOG = <hosted>/index.json

$cargo = (Get-Command cargo -ErrorAction Stop).Source
& $cargo build --locked --release
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

New-Item -ItemType Directory -Force -Path $Out | Out-Null
$indexPath = Join-Path $Out 'index.json'

$index = @{ format = 1; plugins = @() }

# Manifest list mirrors crates/plugins/catalog/*.json
$manifests = Get-ChildItem (Join-Path $root 'plugins\catalog') -Filter '*.json'
foreach ($manifestFile in $manifests) {
    $manifest = Get-Content $manifestFile.FullName -Raw | ConvertFrom-Json
    $id = $manifest.id
    $bin = "argonaut-$id"

    $exe = Get-ChildItem (Join-Path $root 'target\release') -Filter "$bin.exe" | Select-Object -First 1
    if (-not $exe) { throw "Release build did not produce $bin.exe" }

    $bytes = [System.IO.File]::ReadAllBytes($exe.FullName)
    $sha = [System.BitConverter]::ToString(
        [System.Security.Cryptography.SHA256]::HashData($bytes)
    ).Replace('-', '').ToLowerInvariant()

    $os = if ($IsWindows) { 'windows' } elseif ($IsMacOS) { 'macos' } else { 'linux' }
    $arch = if ([Environment]::Is64BitOperatingSystem) { 'x86_64' } else { 'x86' }
    $target = "$os-$arch"

    $file = "$id-$($manifest.version)-$target-$($sha.Substring(0,12)).exe"
    Copy-Item $exe.FullName (Join-Path $Out $file)

    $index.plugins += [ordered]@{
        id        = $manifest.id
        name      = $manifest.name
        author    = $manifest.author
        version   = $manifest.version
        category  = $manifest.category
        description = $manifest.description
        permissions = $manifest.permissions
        fields    = $manifest.fields
        actions   = $manifest.actions
        skills    = $manifest.skills
        targets   = @{ $target = @{ file = $file; sha256 = $sha } }
        reviews   = @()
    }
}

$index.plugins = @($index.plugins | Sort-Object id)
$index | ConvertTo-Json -Depth 8 | Set-Content -Path $indexPath -Encoding utf8

Write-Output "Wrote $indexPath with $($index.plugins.Count) plugin(s)."

if ($Publish) {
    git add -A
    git commit -m "Publish plugin catalog" 2>$null
    git push 2>$null
    Write-Output "Pushed."
}
