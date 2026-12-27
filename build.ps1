# Usage:  build.bat -Repo yourname/vrcast [-Version 0.2.0] [-Publish]
param([string]$Repo, [string]$Version, [switch]$Publish)
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) { throw "Install Rust from https://rustup.rs first." }
if ($Repo) { Set-Content repo.txt $Repo } elseif (Test-Path repo.txt) { $Repo = (Get-Content repo.txt -Raw).Trim() }
if (-not $Repo) { Write-Warning "No -Repo given, so this build cannot update itself." }

$toml = Get-Content Cargo.toml -Raw
if ($Version) {
    if ($Version -notmatch '^\d+\.\d+\.\d+$') { throw "Version must look like 1.2.3" }
    $toml = $toml -replace '(?m)^version = ".*"', "version = `"$Version`""
    Set-Content Cargo.toml $toml -NoNewline
}
$Version = [regex]::Match($toml, '(?m)^version = "(.*)"').Groups[1].Value

$env:VRCAST_REPO = $Repo
cargo build --release
if ($LASTEXITCODE -ne 0) { throw "Build failed." }

New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item target\release\vrcast.exe dist\ -Force
(Get-FileHash dist\vrcast.exe -Algorithm SHA256).Hash.ToLower() | Set-Content dist\vrcast.exe.sha256
if (Test-Path vrcast-guide.pdf) { Copy-Item vrcast-guide.pdf dist\ -Force }
Write-Host "Built v$Version in $PSScriptRoot\dist"

if ($Publish) {
    if (-not $Repo) { throw "-Publish needs -Repo." }
    if (-not (Get-Command gh -ErrorAction SilentlyContinue)) { throw "Install GitHub CLI and run: gh auth login" }
    gh release create "v$Version" dist\vrcast.exe dist\vrcast.exe.sha256 dist\vrcast-guide.pdf --repo $Repo --title "v$Version" --notes "vrcast v$Version"
    if ($LASTEXITCODE -ne 0) { throw "Publishing failed." }
}
