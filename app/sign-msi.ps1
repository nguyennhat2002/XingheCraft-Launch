[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$MsiPath,
    [string]$PfxPath,
    [string]$Password = $env:WINDOWS_CERTIFICATE_PASSWORD,
    [string]$TimestampUrl = "http://timestamp.digicert.com"
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

if (-not (Test-Path $MsiPath -PathType Leaf)) {
    throw "MSI not found: $MsiPath"
}

$signtoolCommand = Get-Command signtool.exe -ErrorAction SilentlyContinue
$signtool = if ($signtoolCommand) {
    $signtoolCommand.Source
} else {
    Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin" -Directory |
        Sort-Object Name -Descending |
        ForEach-Object { Join-Path $_.FullName "x64\signtool.exe" } |
        Where-Object { Test-Path $_ } |
        Select-Object -First 1
}
if (-not $signtool) {
    throw "signtool.exe was not found in PATH or the Windows SDK"
}

$temporaryPfx = $null
$tempRoot = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { $env:TEMP }
if ($PfxPath) {
    $certificatePath = (Resolve-Path $PfxPath).Path
} elseif ($env:WINDOWS_CERTIFICATE_BASE64) {
    $temporaryPfx = Join-Path $tempRoot "xinghe-sign-$([guid]::NewGuid()).pfx"
    [IO.File]::WriteAllBytes(
        $temporaryPfx,
        [Convert]::FromBase64String($env:WINDOWS_CERTIFICATE_BASE64)
    )
    $certificatePath = $temporaryPfx
} else {
    throw "Set WINDOWS_CERTIFICATE_BASE64 or pass -PfxPath"
}

try {
    $arguments = @("sign", "/fd", "SHA256", "/f", $certificatePath)
    if ($Password) {
        $arguments += @("/p", $Password)
    }
    if ($TimestampUrl) {
        $arguments += @("/tr", $TimestampUrl, "/td", "SHA256")
    }
    $arguments += $MsiPath

    & $signtool @arguments
    if ($LASTEXITCODE -ne 0) {
        throw "signtool sign failed with exit code $LASTEXITCODE"
    }

    & $signtool verify /pa /all $MsiPath
    if ($LASTEXITCODE -ne 0) {
        throw "signtool verify failed with exit code $LASTEXITCODE"
    }
    Write-Output "Signed and verified: $MsiPath"
} finally {
    if ($temporaryPfx) {
        Remove-Item -Force $temporaryPfx -ErrorAction SilentlyContinue
    }
}