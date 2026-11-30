[CmdletBinding()]
param(
    [ValidateSet("Normal", "Rollback", "Both")]
    [string]$Variant = "Both",
    [ValidateNotNullOrEmpty()]
    [string]$OutputDir = "dist",
    [ValidateNotNullOrEmpty()]
    [string]$WixCache = (Join-Path $env:LOCALAPPDATA "XingheBuildTools")
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$repositoryRoot = Split-Path -Parent $PSScriptRoot
$project = $PSScriptRoot
$manifest = Join-Path $project "Cargo.toml"
$targetDir = Join-Path $project "target"
$targetTriple = "x86_64-pc-windows-msvc"
$targetBinDir = Join-Path $targetDir "$targetTriple/release"
$wixTargetDir = Join-Path $targetDir "wix"
$wixZipUrl = "https://github.com/wixtoolset/wix3/releases/download/wix3141rtm/wix314-binaries.zip"
$wixZipSha256 = "6ac824e1642d6f7277d0ed7ea09411a508f6116ba6fae0aa5f2c7daa2ff43d31"

function Resolve-FullPath {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Path,
        [Parameter(Mandatory = $true)]
        [string]$BasePath
    )

    if ([IO.Path]::IsPathRooted($Path)) {
        return [IO.Path]::GetFullPath($Path)
    }
    return [IO.Path]::GetFullPath((Join-Path $BasePath $Path))
}

$outputDirFullPath = Resolve-FullPath -Path $OutputDir -BasePath $PSScriptRoot
$wixCacheFullPath = Resolve-FullPath -Path $WixCache -BasePath $repositoryRoot
$wixDir = Join-Path $wixCacheFullPath "wix314"
$wixZip = Join-Path $wixCacheFullPath "wix314-binaries.zip"

if (-not (Test-Path -LiteralPath $wixCacheFullPath -PathType Container)) {
    New-Item -ItemType Directory -Path $wixCacheFullPath | Out-Null
}
if (-not (Test-Path -LiteralPath $wixZip -PathType Leaf)) {
    Invoke-WebRequest -UseBasicParsing -Uri $wixZipUrl -OutFile $wixZip
}
$archiveHash = (Get-FileHash -LiteralPath $wixZip -Algorithm SHA256).Hash.ToLowerInvariant()
if ($archiveHash -ne $wixZipSha256) {
    throw "WiX archive SHA256 mismatch: $archiveHash"
}
$requiredWixTools = @("candle.exe", "light.exe", "dark.exe")
$missingWixTools = @($requiredWixTools | Where-Object {
    -not (Test-Path -LiteralPath (Join-Path $wixDir $_) -PathType Leaf)
})
if ($missingWixTools.Count -gt 0) {
    Expand-Archive -LiteralPath $wixZip -DestinationPath $wixDir -Force
}
foreach ($tool in $requiredWixTools) {
    $toolPath = Join-Path $wixDir $tool
    if (-not (Test-Path -LiteralPath $toolPath -PathType Leaf)) {
        throw "Verified WiX tool not found: $toolPath"
    }
}
if (-not (Get-Command cargo-wix -ErrorAction SilentlyContinue)) {
    throw "cargo-wix is required. Run: cargo install cargo-wix --version 0.3.9 --locked"
}

$env:CARGO_NET_OFFLINE = "true"
$env:CARGO_TARGET_DIR = $targetDir

$metadataOutput = & cargo metadata --no-deps --format-version 1 --manifest-path $manifest
if ($LASTEXITCODE -ne 0) {
    throw "cargo metadata failed with exit code $LASTEXITCODE"
}
$metadata = ($metadataOutput -join [Environment]::NewLine) | ConvertFrom-Json
$packages = @($metadata.packages | Where-Object { $_.name -eq "xinghe-launcher" })
if ($packages.Count -ne 1) {
    throw "Expected exactly one xinghe-launcher package in Cargo metadata, found $($packages.Count)."
}
$version = [string]$packages[0].version
if ($version.Length -eq 0) {
    throw "Cargo package version is empty."
}

& cargo build --locked --release --manifest-path $manifest --target $targetTriple --bin xinghe-launcher
if ($LASTEXITCODE -ne 0) {
    throw "cargo build failed with exit code $LASTEXITCODE"
}
$compiledExe = Join-Path $targetBinDir "xinghe-launcher.exe"
if (-not (Test-Path -LiteralPath $compiledExe -PathType Leaf)) {
    throw "Compiled launcher not found: $compiledExe"
}

New-Item -ItemType Directory -Force -Path $outputDirFullPath | Out-Null

function Remove-StaleWixObjects {
    if (Test-Path -LiteralPath $wixTargetDir -PathType Container) {
        Get-ChildItem -LiteralPath $wixTargetDir -Filter "*.wixobj" -File -Force |
            ForEach-Object { Remove-Item -LiteralPath $_.FullName -Force }
    }
}

function Invoke-PackageVariant {
    param(
        [Parameter(Mandatory = $true)]
        [ValidateSet("Normal", "Rollback")]
        [string]$PackageVariant,
        [Parameter(Mandatory = $true)]
        [string]$OutputPath
    )

    Remove-StaleWixObjects
    $arguments = @(
        "wix",
        $manifest,
        "--bin-path", $wixDir,
        "--nocapture",
        "--no-build",
        "--target", $targetTriple,
        "--target-bin-dir", $targetBinDir,
        "--output", $OutputPath
    )
    if ($PackageVariant -eq "Rollback") {
        $arguments += @("--compiler-arg", "-dAllowDowngrades=yes")
    }

    & cargo @arguments
    if ($LASTEXITCODE -ne 0) {
        throw "cargo wix failed for $PackageVariant with exit code $LASTEXITCODE"
    }
    if (-not (Test-Path -LiteralPath $OutputPath -PathType Leaf)) {
        throw "$PackageVariant MSI output was not found: $OutputPath"
    }
    Write-Output $OutputPath
}

$normalPath = Join-Path $outputDirFullPath "xinghe-launcher-windows-x64-$version.msi"
$rollbackPath = Join-Path $outputDirFullPath "xinghe-launcher-windows-x64-$version-rollback.msi"
if ($Variant -in @("Normal", "Both")) {
    Invoke-PackageVariant -PackageVariant "Normal" -OutputPath $normalPath
}
if ($Variant -in @("Rollback", "Both")) {
    Invoke-PackageVariant -PackageVariant "Rollback" -OutputPath $rollbackPath
}
