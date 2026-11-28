[CmdletBinding()]
param(
    [string]$WixCache = (Join-Path $env:LOCALAPPDATA "XingheBuildTools")
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$project = $PSScriptRoot
$wixZipUrl = "https://github.com/wixtoolset/wix3/releases/download/wix3141rtm/wix314-binaries.zip"
$wixZipSha256 = "6ac824e1642d6f7277d0ed7ea09411a508f6116ba6fae0aa5f2c7daa2ff43d31"
$wixDir = Join-Path $WixCache "wix314"
$wixZip = Join-Path $WixCache "wix314-binaries.zip"

New-Item -ItemType Directory -Force -Path $WixCache | Out-Null
if (Test-Path $wixZip) {
    $cachedHash = (Get-FileHash $wixZip -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($cachedHash -ne $wixZipSha256) {
        Remove-Item -Force $wixZip
    }
}
if (-not (Test-Path $wixZip)) {
    Invoke-WebRequest -UseBasicParsing -Uri $wixZipUrl -OutFile $wixZip
}
$archiveHash = (Get-FileHash $wixZip -Algorithm SHA256).Hash.ToLowerInvariant()
if ($archiveHash -ne $wixZipSha256) {
    throw "WiX archive SHA256 mismatch: $archiveHash"
}
if (-not (Test-Path (Join-Path $wixDir "candle.exe"))) {
    if (Test-Path $wixDir) {
        Remove-Item -Recurse -Force $wixDir
    }
    Expand-Archive -Path $wixZip -DestinationPath $wixDir -Force
}

if (-not (Get-Command cargo-wix -ErrorAction SilentlyContinue)) {
    throw "cargo-wix is required. Run: cargo install cargo-wix --version 0.3.9 --locked"
}

Push-Location $project
try {
    & cargo wix --bin-path $wixDir --nocapture
    if ($LASTEXITCODE -ne 0) {
        throw "cargo wix failed with exit code $LASTEXITCODE"
    }
    $msi = Get-ChildItem -Path (Join-Path $project "target\wix") -Filter *.msi |
        Sort-Object LastWriteTime -Descending |
        Select-Object -First 1
    if (-not $msi) {
        throw "MSI output was not found under target\wix"
    }
    Write-Output "MSI: $($msi.FullName)"
} finally {
    Pop-Location
}