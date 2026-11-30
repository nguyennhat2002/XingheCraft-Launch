[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [Parameter(Mandatory = $true)]
    [string]$CurrentNormalMsi,
    [Parameter(Mandatory = $true)]
    [string]$CurrentRollbackMsi,
    [Parameter(Mandatory = $true)]
    [string]$PreviousNormalMsi,
    [Parameter(Mandatory = $true)]
    [string]$PreviousRollbackMsi,
    [Parameter(Mandatory = $true)]
    [string]$ExpectedCurrentVersion,
    [Parameter(Mandatory = $true)]
    [string]$ExpectedPreviousVersion,
    [Parameter(Mandatory = $true)]
    [string]$WorkDir,
    [string]$WixCache = (Join-Path $env:LOCALAPPDATA "XingheBuildTools"),
    [string]$SoftwareOpenGlDir = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$expectedUpgradeCode = "{CA57A217-82E7-4C05-BE41-A070B8FDD745}"
$wixZipSha256 = "6ac824e1642d6f7277d0ed7ea09411a508f6116ba6fae0aa5f2c7daa2ff43d31"
$installedExe = Join-Path $env:LOCALAPPDATA "Xinghe Launcher\xinghe-launcher.exe"
$startupTimeoutSeconds = 90
$quitTimeoutSeconds = 30
$installerTimeoutMilliseconds = 900000

function Resolve-RootedFullPath {
    param(
        [Parameter(Mandatory = $true)][AllowEmptyString()][string]$Path,
        [Parameter(Mandatory = $true)][string]$Label
    )
    if ([string]::IsNullOrWhiteSpace($Path)) {
        throw "$Label must be a nonempty rooted path."
    }
    # A drive-relative path such as C:foo is rooted according to .NET but is not safe here.
    if ($Path -notmatch '^(?:[A-Za-z]:[\\/].+|\\\\[^\\]+\\[^\\]+(?:[\\/].*)?)$') {
        throw "$Label must be an absolute rooted path: $Path"
    }
    try {
        return [IO.Path]::GetFullPath($Path)
    } catch {
        throw "$Label is not a syntactically valid rooted path: $($_.Exception.Message)"
    }
}

function ConvertTo-StableVersion {
    param([Parameter(Mandatory = $true)][AllowEmptyString()][string]$Value)
    if ($Value -notmatch '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$') {
        throw "Expected a stable version in no-leading-zero MAJOR.MINOR.PATCH format; got '$Value'."
    }
    $parsed = $null
    if (-not [Version]::TryParse($Value, [ref]$parsed)) {
        throw "Version '$Value' cannot be represented by System.Version."
    }
    return $parsed
}

function Assert-ExactAssetFilename {
    param(
        [Parameter(Mandatory = $true)][string]$Path,
        [Parameter(Mandatory = $true)][string]$Version,
        [Parameter(Mandatory = $true)][ValidateSet("Normal", "Rollback")][string]$Intent
    )
    $suffix = if ($Intent -eq "Rollback") { "-rollback" } else { "" }
    $expected = "xinghe-launcher-windows-x64-$Version$suffix.msi"
    $actual = [IO.Path]::GetFileName($Path)
    if (-not [string]::Equals($actual, $expected, [StringComparison]::Ordinal)) {
        throw "$Intent MSI filename must be exactly '$expected'; got '$actual'."
    }
}

function New-SmokeSentinel {
    return "xinghe-smoke-sentinel-" + [Guid]::NewGuid().ToString("N")
}

function Write-SmokeSeedState {
    param(
        [Parameter(Mandatory = $true)][string]$DataDir,
        [Parameter(Mandatory = $true)][string]$Sentinel
    )
    if ([string]::IsNullOrWhiteSpace($Sentinel)) { throw "Sentinel must not be empty." }
    New-Item -ItemType Directory -Path $DataDir -Force | Out-Null
    $seed = [ordered]@{
        settings = [ordered]@{
            dismissed_notices = @($Sentinel, "tray-hint")
            close_to_tray = $true
            automatic_checks = $false
        }
    }
    $json = $seed | ConvertTo-Json -Depth 10
    [IO.File]::WriteAllText((Join-Path $DataDir "state.json"), $json, (New-Object Text.UTF8Encoding($false)))
}

function Test-SmokeSentinel {
    param(
        [Parameter(Mandatory = $true)][string]$DataDir,
        [Parameter(Mandatory = $true)][string]$Sentinel
    )
    $statePath = Join-Path $DataDir "state.json"
    if (-not (Test-Path -LiteralPath $statePath -PathType Leaf)) {
        throw "State sentinel check failed: state.json is missing."
    }
    try {
        $state = [IO.File]::ReadAllText($statePath) | ConvertFrom-Json
    } catch {
        throw "State sentinel check failed: state.json is invalid: $($_.Exception.Message)"
    }
    $notices = @($state.settings.dismissed_notices)
    foreach ($notice in $notices) {
        if ([string]::Equals([string]$notice, $Sentinel, [StringComparison]::Ordinal)) {
            return $true
        }
    }
    throw "State sentinel check failed: the unique sentinel was not preserved."
}

function Assert-MsiExitCode {
    param(
        [Parameter(Mandatory = $true)][int]$ExitCode,
        [Parameter(Mandatory = $true)][string]$Operation
    )
    if ($ExitCode -notin @(0, 1641, 3010)) {
        throw "$Operation failed with disallowed MSI exit code $ExitCode; only 0, 1641, and 3010 are accepted."
    }
    if ($ExitCode -ne 0) {
        Write-Warning "$Operation returned reboot-required MSI exit code $ExitCode; all subsequent assertions still apply."
    }
}

function Assert-Equal {
    param([string]$Actual, [string]$Expected, [string]$Message)
    if (-not [string]::Equals([string]$Actual, [string]$Expected, [StringComparison]::Ordinal)) {
        throw "$Message Expected '$Expected', actual '$Actual'."
    }
}

function Normalize-Guid {
    param([string]$Value)
    $text = ([string]$Value).Trim()
    if ($text.Length -ge 2 -and $text.StartsWith("{") -and $text.EndsWith("}")) {
        $text = $text.Substring(1, $text.Length - 2)
    }
    $parsed = [Guid]::Parse($text)
    return "{" + $parsed.ToString().ToUpperInvariant() + "}"
}

function Assert-DistinctProductCodes {
    param([Parameter(Mandatory = $true)][string[]]$ProductCodes)
    $normalized = @($ProductCodes | ForEach-Object { Normalize-Guid -Value $_ })
    $unique = @($normalized | Sort-Object -Unique)
    if ($unique.Count -ne $normalized.Count) {
        throw "MSI ProductCodes must be fresh and distinct across all smoke variants: $($normalized -join ', ')"
    }
}

function Release-ComObject {
    param([object]$ComObject)
    if ($null -ne $ComObject) {
        [void][Runtime.InteropServices.Marshal]::ReleaseComObject($ComObject)
    }
}

function Read-MsiContract {
    param([Parameter(Mandatory = $true)][string]$Path)
    $installer = New-Object -ComObject WindowsInstaller.Installer
    $database = $null
    $view = $null
    try {
        # msiOpenDatabaseModeReadOnly = 0; no transaction or commit is used.
        $database = $installer.OpenDatabase($Path, 0)
        $properties = @{}
        $view = $database.OpenView('SELECT `Property`, `Value` FROM `Property` WHERE `Property` = ''ProductVersion'' OR `Property` = ''ProductCode'' OR `Property` = ''UpgradeCode''')
        [void]$view.Execute()
        while ($null -ne ($record = $view.Fetch())) {
            $properties[$record.StringData(1)] = $record.StringData(2)
        }
        [void]$view.Close()
        $view = $null

        $conditions = New-Object Collections.Generic.List[string]
        $view = $database.OpenView('SELECT `Name` FROM `_Tables` WHERE `Name` = ''LaunchCondition''')
        [void]$view.Execute()
        $hasLaunchCondition = $null -ne $view.Fetch()
        [void]$view.Close()
        $view = $null
        if ($hasLaunchCondition) {
            $view = $database.OpenView('SELECT `Condition` FROM `LaunchCondition`')
            [void]$view.Execute()
            while ($null -ne ($record = $view.Fetch())) {
                $condition = [string]$record.StringData(1)
                if ($condition.Length -gt 0) { [void]$conditions.Add($condition) }
            }
            [void]$view.Close()
            $view = $null
        }
        return [pscustomobject]@{
            ProductVersion = $properties["ProductVersion"]
            ProductCode = $properties["ProductCode"]
            UpgradeCode = $properties["UpgradeCode"]
            DowngradeConditions = @($conditions | Where-Object { $_ -like "*WIX_DOWNGRADE_DETECTED*" })
        }
    } finally {
        if ($null -ne $view) { try { [void]$view.Close() } catch { } }
        Release-ComObject $view
        Release-ComObject $database
        Release-ComObject $installer
    }
}

function Assert-MsiContract {
    param(
        [Parameter(Mandatory = $true)][string]$Path,
        [Parameter(Mandatory = $true)][string]$Version,
        [Parameter(Mandatory = $true)][ValidateSet("Normal", "Rollback")][string]$Intent
    )
    $contract = Read-MsiContract -Path $Path
    Assert-Equal -Actual ([string]$contract.ProductVersion) -Expected $Version -Message "$Intent MSI ProductVersion mismatch."
    Assert-Equal -Actual (Normalize-Guid -Value $contract.UpgradeCode) -Expected $expectedUpgradeCode -Message "$Intent MSI UpgradeCode changed."
    if ([string]::IsNullOrWhiteSpace([string]$contract.ProductCode)) {
        throw "$Intent MSI ProductCode is empty."
    }
    if ($Intent -eq "Normal") {
        if ($contract.DowngradeConditions -cnotcontains "NOT WIX_DOWNGRADE_DETECTED") {
            throw "Normal MSI must contain LaunchCondition 'NOT WIX_DOWNGRADE_DETECTED'."
        }
    } elseif ($contract.DowngradeConditions.Count -ne 0) {
        throw "Rollback MSI must omit WIX_DOWNGRADE_DETECTED from LaunchCondition."
    }
    Write-Host "$Intent MSI contract PASS: ProductVersion=$Version UpgradeCode=$expectedUpgradeCode ProductCode=$($contract.ProductCode)"
    return $contract
}

function Get-MsiPayloadHash {
    param(
        [Parameter(Mandatory = $true)][string]$MsiPath,
        [Parameter(Mandatory = $true)][string]$ExtractionRoot,
        [Parameter(Mandatory = $true)][string]$DarkPath
    )
    $extractionDir = Join-Path $ExtractionRoot ([Guid]::NewGuid().ToString("N"))
    $previousWixTemp = [Environment]::GetEnvironmentVariable("WIX_TEMP", "Process")
    New-Item -ItemType Directory -Path $extractionDir | Out-Null
    try {
        [Environment]::SetEnvironmentVariable("WIX_TEMP", $extractionDir, "Process")
        $source = Join-Path $extractionDir "extracted.wxs"
        $darkLog = Join-Path $script:LogDir ("dark-" + [Guid]::NewGuid().ToString("N") + ".log")
        & $DarkPath -nologo -x $extractionDir -o $source $MsiPath *> $darkLog
        if ($LASTEXITCODE -ne 0) { throw "dark.exe failed for '$MsiPath' with exit code $LASTEXITCODE; see $darkLog." }
        $payloads = @(Get-ChildItem -LiteralPath $extractionDir -Filter "exe0" -File -Recurse)
        if ($payloads.Count -ne 1) {
            throw "Expected exactly one extracted WiX exe0 payload in '$MsiPath'; found $($payloads.Count)."
        }
        return (Get-FileHash -LiteralPath $payloads[0].FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    } finally {
        [Environment]::SetEnvironmentVariable("WIX_TEMP", $previousWixTemp, "Process")
        if (Test-Path -LiteralPath $extractionDir) { Remove-Item -LiteralPath $extractionDir -Recurse -Force }
    }
}

function Install-SoftwareOpenGl {
    param(
        [Parameter(Mandatory = $true)][string]$SourceDir,
        [Parameter(Mandatory = $true)][string]$InstallExe
    )
    $installDir = Split-Path -Parent $InstallExe
    if (-not (Test-Path -LiteralPath $installDir -PathType Container)) {
        throw "Software OpenGL install directory is missing: $installDir"
    }
    foreach ($name in @("opengl32.dll", "libgallium_wgl.dll")) {
        $source = Join-Path $SourceDir $name
        if (-not (Test-Path -LiteralPath $source -PathType Leaf)) {
            throw "Software OpenGL runtime is missing $name in $SourceDir"
        }
        $destination = Join-Path $installDir $name
        if (Test-Path -LiteralPath $destination -PathType Leaf) {
            $sourceHash = (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash
            $destinationHash = (Get-FileHash -LiteralPath $destination -Algorithm SHA256).Hash
            if ($sourceHash -ceq $destinationHash) { continue }
        }
        Copy-Item -LiteralPath $source -Destination $destination -Force
    }
    $localMarker = "$InstallExe.local"
    if (-not (Test-Path -LiteralPath $localMarker -PathType Leaf) -or
        (Get-Item -LiteralPath $localMarker).Length -ne 0) {
        [IO.File]::WriteAllText($localMarker, "", (New-Object Text.UTF8Encoding($false)))
    }
}

function Quote-WindowsArgument {
    param([Parameter(Mandatory = $true)][string]$Value)
    if ($Value.Contains('"')) { throw "Quotes are not supported in smoke command arguments." }
    return '"' + $Value + '"'
}

function Invoke-MsiInstall {
    param(
        [Parameter(Mandatory = $true)][string]$MsiPath,
        [Parameter(Mandatory = $true)][string]$LogPath,
        [Parameter(Mandatory = $true)][string]$Operation
    )
    $arguments = "/i $(Quote-WindowsArgument $MsiPath) /passive /norestart /l*v $(Quote-WindowsArgument $LogPath)"
    $startInfo = New-Object Diagnostics.ProcessStartInfo
    $startInfo.FileName = "msiexec.exe"
    $startInfo.Arguments = $arguments
    $startInfo.UseShellExecute = $false
    $startInfo.CreateNoWindow = $true
    $startInfo.WorkingDirectory = $script:RunDir
    $process = New-Object Diagnostics.Process
    $process.StartInfo = $startInfo
    Write-Output "INSTALL $Operation : msiexec.exe $arguments"
    if (-not $process.Start()) { throw "$Operation could not start msiexec." }
    $script:OwnedProcesses.Add($process)
    if (-not $process.WaitForExit($installerTimeoutMilliseconds)) {
        throw "$Operation timed out waiting for msiexec; see $LogPath."
    }
    $exitCode = $process.ExitCode
    Assert-MsiExitCode -ExitCode $exitCode -Operation $Operation
    Write-Output "INSTALL $Operation exit code: $exitCode"
}

function Start-Launcher {
    param(
        [Parameter(Mandatory = $true)][string]$ExePath,
        [Parameter(Mandatory = $true)][string[]]$Arguments,
        [Parameter(Mandatory = $true)][string]$Label
    )
    $startInfo = New-Object Diagnostics.ProcessStartInfo
    $startInfo.FileName = $ExePath
    $startInfo.Arguments = (($Arguments | ForEach-Object { Quote-WindowsArgument $_ }) -join " ")
    $startInfo.WorkingDirectory = Split-Path -Parent $ExePath
    $startInfo.UseShellExecute = $false
    $startInfo.CreateNoWindow = $true
    $startInfo.RedirectStandardOutput = $true
    $startInfo.RedirectStandardError = $true
    $process = New-Object Diagnostics.Process
    $process.StartInfo = $startInfo
    Write-Host "START $Label PID pending: $ExePath $($startInfo.Arguments)"
    if (-not $process.Start()) { throw "$Label could not start." }
    $script:OwnedProcesses.Add($process)
    $logId = [Guid]::NewGuid().ToString("N")
    $safeLabel = $Label -replace '[^A-Za-z0-9._-]', '_'
    $stdoutPath = Join-Path $script:LogDir "launcher-$logId-$safeLabel-stdout.log"
    $stderrPath = Join-Path $script:LogDir "launcher-$logId-$safeLabel-stderr.log"
    $stdoutStream = New-Object IO.FileStream($stdoutPath, [IO.FileMode]::Create, [IO.FileAccess]::Write, [IO.FileShare]::ReadWrite)
    $stderrStream = New-Object IO.FileStream($stderrPath, [IO.FileMode]::Create, [IO.FileAccess]::Write, [IO.FileShare]::ReadWrite)
    $script:LogWriters.Add(@($process, $stdoutStream, $stderrStream, $null, $null))
    $stdoutCopy = $process.StandardOutput.BaseStream.CopyToAsync($stdoutStream)
    $stderrCopy = $process.StandardError.BaseStream.CopyToAsync($stderrStream)
    $script:LogWriters[$script:LogWriters.Count - 1] = @($process, $stdoutStream, $stderrStream, $stdoutCopy, $stderrCopy)
    Write-Host "START $Label PID: $($process.Id)"
    Write-Host "START $Label stdout: $stdoutPath"
    Write-Host "START $Label stderr: $stderrPath"
    return $process
}

function Wait-ForIpc {
    param([Parameter(Mandatory = $true)][Diagnostics.Process]$Process, [Parameter(Mandatory = $true)][string]$Label)
    $deadline = [DateTime]::UtcNow.AddSeconds($startupTimeoutSeconds)
    while ([DateTime]::UtcNow -lt $deadline) {
        if ($Process.HasExited) { throw "$Label exited early with code $($Process.ExitCode)." }
        $window = [XingheSmokeNative]::FindIpcWindow()
        if ($window -ne [IntPtr]::Zero) {
            $owner = [XingheSmokeNative]::GetWindowProcessId($window)
            if ($owner -ne [uint32]$Process.Id) {
                throw "$Label observed a stale production IPC window owned by PID $owner instead of $($Process.Id)."
            }
            return $window
        }
        Start-Sleep -Milliseconds 200
    }
    throw "$Label timed out waiting for production IPC readiness."
}

function Wait-ForMainWindow {
    param(
        [Parameter(Mandatory = $true)][Diagnostics.Process]$Process,
        [Parameter(Mandatory = $true)][bool]$Visible,
        [Parameter(Mandatory = $true)][string]$Label
    )
    $deadline = [DateTime]::UtcNow.AddSeconds($startupTimeoutSeconds)
    while ([DateTime]::UtcNow -lt $deadline) {
        if ($Process.HasExited) { throw "$Label exited early with code $($Process.ExitCode)." }
        $window = [XingheSmokeNative]::FindMainWindow([uint32]$Process.Id)
        if ($window -ne [IntPtr]::Zero -and [XingheSmokeNative]::IsWindowVisible($window) -eq $Visible) {
            return $window
        }
        Start-Sleep -Milliseconds 200
    }
    throw "$Label timed out waiting for its $(if ($Visible) { 'visible' } else { 'hidden' }) main window."
}

function Wait-ForVisibleHandle {
    param(
        [Parameter(Mandatory = $true)][Diagnostics.Process]$Process,
        [Parameter(Mandatory = $true)][IntPtr]$Window,
        [Parameter(Mandatory = $true)][string]$Label
    )
    $deadline = [DateTime]::UtcNow.AddSeconds($startupTimeoutSeconds)
    while ([DateTime]::UtcNow -lt $deadline) {
        if ($Process.HasExited) { throw "$Label exited early with code $($Process.ExitCode)." }
        if (-not [XingheSmokeNative]::IsWindow($Window)) { throw "$Label main window disappeared before reopen." }
        if ([XingheSmokeNative]::GetWindowProcessId($Window) -ne [uint32]$Process.Id) {
            throw "$Label main window is no longer owned by the original PID."
        }
        if ([XingheSmokeNative]::IsWindowVisible($Window)) { return }
        Start-Sleep -Milliseconds 200
    }
    throw "$Label timed out waiting for second-process activation to reopen the original PID's main window."
}

function Wait-ForProcessExit {
    param(
        [Parameter(Mandatory = $true)][Diagnostics.Process]$Process,
        [Parameter(Mandatory = $true)][string]$Label
    )
    if (-not $Process.WaitForExit($quitTimeoutSeconds * 1000)) {
        throw "$Label did not exit within $quitTimeoutSeconds seconds."
    }
    if ($Process.ExitCode -ne 0) { throw "$Label exited with nonzero code $($Process.ExitCode)." }
}

function Invoke-CleanQuit {
    param(
        [Parameter(Mandatory = $true)][string]$ExePath,
        [Parameter(Mandatory = $true)][Diagnostics.Process]$Process,
        [Parameter(Mandatory = $true)][string]$Label
    )
    Write-Output "QUIT $Label via production --quit"
    $quitProcess = Start-Launcher -ExePath $ExePath -Arguments @("--quit") -Label "$Label-quit"
    Wait-ForProcessExit -Process $quitProcess -Label "$Label quit command"
    Wait-ForProcessExit -Process $Process -Label $Label
    Write-Output "QUIT $Label PASS"
}

function Assert-InstalledPayload {
    param(
        [Parameter(Mandatory = $true)][string]$ExpectedHash,
        [Parameter(Mandatory = $true)][string]$ExpectedVersion,
        [Parameter(Mandatory = $true)][string]$Label,
        [Parameter(Mandatory = $true)][string]$ExePath
    )
    if (-not (Test-Path -LiteralPath $ExePath -PathType Leaf)) {
        throw "$Label installed EXE is missing: $ExePath"
    }
    $actual = (Get-FileHash -LiteralPath $ExePath -Algorithm SHA256).Hash.ToLowerInvariant()
    Assert-Equal -Actual $actual -Expected $ExpectedHash -Message "$Label installed EXE SHA-256 does not match the MSI payload."
    $productVersion = [Diagnostics.FileVersionInfo]::GetVersionInfo($ExePath).ProductVersion
    Assert-Equal -Actual ([string]$productVersion) -Expected $ExpectedVersion -Message "$Label installed EXE ProductVersion mismatch."
    Write-Output "$Label installed EXE PASS: ProductVersion=$ExpectedVersion SHA256=$actual"
}

function Capture-FailureScreenshot {
    param([Parameter(Mandatory = $true)][string]$Path)
    try {
        Add-Type -AssemblyName System.Drawing
        Add-Type -AssemblyName System.Windows.Forms
        $bounds = [Windows.Forms.SystemInformation]::VirtualScreen
        $bitmap = New-Object Drawing.Bitmap($bounds.Width, $bounds.Height)
        $graphics = [Drawing.Graphics]::FromImage($bitmap)
        try {
            $graphics.CopyFromScreen($bounds.Location, [Drawing.Point]::Empty, $bounds.Size)
            $bitmap.Save($Path, [Drawing.Imaging.ImageFormat]::Png)
        } finally {
            $graphics.Dispose()
            $bitmap.Dispose()
        }
        Write-Output "Failure screenshot: $Path"
    } catch {
        Write-Warning "Could not capture failure screenshot: $($_.Exception.Message)"
    }
}

# -WhatIf deliberately stops after syntax-only validation. No file, MSI, WiX,
# process, screenshot, or installer operation is permitted above this point.
$currentNormalFull = Resolve-RootedFullPath -Path $CurrentNormalMsi -Label "CurrentNormalMsi"
$currentRollbackFull = Resolve-RootedFullPath -Path $CurrentRollbackMsi -Label "CurrentRollbackMsi"
$previousNormalFull = Resolve-RootedFullPath -Path $PreviousNormalMsi -Label "PreviousNormalMsi"
$previousRollbackFull = Resolve-RootedFullPath -Path $PreviousRollbackMsi -Label "PreviousRollbackMsi"
$workDirFull = Resolve-RootedFullPath -Path $WorkDir -Label "WorkDir"
$wixCacheFull = Resolve-RootedFullPath -Path $WixCache -Label "WixCache"
$softwareOpenGlFull = if ([string]::IsNullOrWhiteSpace($SoftwareOpenGlDir)) {
    $null
} else {
    Resolve-RootedFullPath -Path $SoftwareOpenGlDir -Label "SoftwareOpenGlDir"
}
$currentVersion = ConvertTo-StableVersion -Value $ExpectedCurrentVersion
$previousVersion = ConvertTo-StableVersion -Value $ExpectedPreviousVersion
if ($previousVersion -ge $currentVersion) { throw "Previous version must be strictly lower than Current version." }
Assert-ExactAssetFilename -Path $currentNormalFull -Version $ExpectedCurrentVersion -Intent "Normal"
Assert-ExactAssetFilename -Path $currentRollbackFull -Version $ExpectedCurrentVersion -Intent "Rollback"
Assert-ExactAssetFilename -Path $previousNormalFull -Version $ExpectedPreviousVersion -Intent "Normal"
Assert-ExactAssetFilename -Path $previousRollbackFull -Version $ExpectedPreviousVersion -Intent "Rollback"

if ($WhatIfPreference) {
    Write-Output "PASS: -WhatIf validated parameters, rooted paths, stable versions, and exact case-sensitive filenames without side effects."
    return
}

foreach ($path in @($currentNormalFull, $currentRollbackFull, $previousNormalFull, $previousRollbackFull)) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "MSI not found: $path" }
}
if ($null -ne $softwareOpenGlFull) {
    foreach ($name in @("opengl32.dll", "libgallium_wgl.dll")) {
        if (-not (Test-Path -LiteralPath (Join-Path $softwareOpenGlFull $name) -PathType Leaf)) {
            throw "Software OpenGL runtime is missing $name in $softwareOpenGlFull"
        }
    }
}

$script:RunDir = $null
$script:LogDir = $null
$script:OwnedProcesses = New-Object Collections.Generic.List[Diagnostics.Process]
$script:LogWriters = New-Object Collections.Generic.List[object]
$transcriptStarted = $false
$succeeded = $false
$previousDataDir = [Environment]::GetEnvironmentVariable("XINGHE_DATA_DIR", "Process")
$failureScreenshot = $null
$softwareGlNames = @("GALLIUM_DRIVER", "LIBGL_ALWAYS_SOFTWARE", "MESA_GL_VERSION_OVERRIDE")
$previousSoftwareGl = @{}
if ($null -ne $softwareOpenGlFull) {
    foreach ($name in $softwareGlNames) {
        $previousSoftwareGl[$name] = [Environment]::GetEnvironmentVariable($name, "Process")
    }
}

if (-not (Test-Path -LiteralPath $workDirFull -PathType Container)) {
    if (Test-Path -LiteralPath $workDirFull) { throw "WorkDir exists but is not a directory: $workDirFull" }
    New-Item -ItemType Directory -Path $workDirFull -Force | Out-Null
    $script:RunDir = $workDirFull
} else {
    $script:RunDir = Join-Path $workDirFull ("xinghe-smoke-" + [Guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Path $script:RunDir | Out-Null
}
$script:LogDir = Join-Path $script:RunDir "logs"
New-Item -ItemType Directory -Path $script:LogDir | Out-Null
$dataDir = Join-Path $script:RunDir "data"
$extractionRoot = Join-Path $script:RunDir "extracted"
New-Item -ItemType Directory -Path $extractionRoot | Out-Null
$failureScreenshot = Join-Path $script:RunDir "failure.png"
Start-Transcript -Path (Join-Path $script:LogDir "smoke-transcript.txt") -Append | Out-Null
$transcriptStarted = $true

try {
    Write-Output "SMOKE stage: preflight"
    if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) {
        throw "The real-process upgrade smoke is supported only on Windows."
    }
    $existing = @(Get-Process -Name "xinghe-launcher" -ErrorAction SilentlyContinue)
    if ($existing.Count -gt 0) { throw "Refusing machine-changing smoke: xinghe-launcher process already exists." }
    if (-not ("XingheSmokeNative" -as [type])) {
        Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;

public static class XingheSmokeNative {
    private const string IpcClass = "XingheLauncher.Ipc.013";
    private const string MainTitle = "Xinghe Launcher";
    private delegate bool EnumWindowsProc(IntPtr window, IntPtr parameter);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr FindWindowW(string className, string windowName);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern uint GetWindowThreadProcessId(IntPtr window, out uint processId);
    [DllImport("user32.dll", EntryPoint = "IsWindowVisible")]
    private static extern bool IsWindowVisibleNative(IntPtr window);
    [DllImport("user32.dll", EntryPoint = "IsWindow")]
    private static extern bool IsWindowNative(IntPtr window);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern int GetWindowTextW(IntPtr window, StringBuilder text, int count);
    [DllImport("user32.dll")]
    private static extern bool EnumWindows(EnumWindowsProc callback, IntPtr parameter);

    public static IntPtr FindIpcWindow() { return FindWindowW(IpcClass, null); }
    public static uint GetWindowProcessId(IntPtr window) {
        uint processId;
        return GetWindowThreadProcessId(window, out processId) == 0 ? 0 : processId;
    }
    public static bool IsWindowVisible(IntPtr window) { return IsWindowVisibleNative(window); }
    public static bool IsWindow(IntPtr window) { return IsWindowNative(window); }

    public static IntPtr FindMainWindow(uint processId) {
        IntPtr found = IntPtr.Zero;
        EnumWindowsProc callback = delegate(IntPtr window, IntPtr parameter) {
            uint owner = GetWindowProcessId(window);
            if (owner == processId) {
                StringBuilder text = new StringBuilder(256);
                int length = GetWindowTextW(window, text, text.Capacity);
                if (length > 0 && text.ToString(0, length) == MainTitle) {
                    found = window;
                    return false;
                }
            }
            return true;
        };
        EnumWindows(callback, IntPtr.Zero);
        GC.KeepAlive(callback);
        return found;
    }
}
'@
    }
    if ([XingheSmokeNative]::FindIpcWindow() -ne [IntPtr]::Zero) {
        throw "Refusing machine-changing smoke: production IPC window already exists."
    }

    Write-Output "SMOKE stage: verify MSI contracts and extract payload hashes"
    $wixZip = Join-Path $wixCacheFull "wix314-binaries.zip"
    $dark = Join-Path $wixCacheFull "wix314/dark.exe"
    if (-not (Test-Path -LiteralPath $wixZip -PathType Leaf)) { throw "Verified WiX archive not found: $wixZip" }
    Assert-Equal -Actual (Get-FileHash -LiteralPath $wixZip -Algorithm SHA256).Hash.ToLowerInvariant() -Expected $wixZipSha256 -Message "WiX archive SHA-256 mismatch."
    if (-not (Test-Path -LiteralPath $dark -PathType Leaf)) { throw "WiX dark.exe not found: $dark" }

    $previousNormalContract = Assert-MsiContract -Path $previousNormalFull -Version $ExpectedPreviousVersion -Intent "Normal"
    $currentNormalContract = Assert-MsiContract -Path $currentNormalFull -Version $ExpectedCurrentVersion -Intent "Normal"
    $currentRollbackContract = Assert-MsiContract -Path $currentRollbackFull -Version $ExpectedCurrentVersion -Intent "Rollback"
    $previousRollbackContract = Assert-MsiContract -Path $previousRollbackFull -Version $ExpectedPreviousVersion -Intent "Rollback"
    Assert-DistinctProductCodes -ProductCodes @(
        $previousNormalContract.ProductCode
        $currentNormalContract.ProductCode
        $currentRollbackContract.ProductCode
        $previousRollbackContract.ProductCode
    )
    $payloadHashes = @{
        PreviousNormal = Get-MsiPayloadHash -MsiPath $previousNormalFull -ExtractionRoot $extractionRoot -DarkPath $dark
        CurrentNormal = Get-MsiPayloadHash -MsiPath $currentNormalFull -ExtractionRoot $extractionRoot -DarkPath $dark
        CurrentRollback = Get-MsiPayloadHash -MsiPath $currentRollbackFull -ExtractionRoot $extractionRoot -DarkPath $dark
        PreviousRollback = Get-MsiPayloadHash -MsiPath $previousRollbackFull -ExtractionRoot $extractionRoot -DarkPath $dark
    }
    Write-Output "MSI payload SHA256 values: $($payloadHashes | ConvertTo-Json -Compress)"

    $sentinel = New-SmokeSentinel
    Write-SmokeSeedState -DataDir $dataDir -Sentinel $sentinel
    [Environment]::SetEnvironmentVariable("XINGHE_DATA_DIR", $dataDir, "Process")
    Write-Output "Temporary XINGHE_DATA_DIR: $dataDir"
    if ($null -ne $softwareOpenGlFull) {
        $env:GALLIUM_DRIVER = "llvmpipe"
        $env:LIBGL_ALWAYS_SOFTWARE = "1"
        $env:MESA_GL_VERSION_OVERRIDE = "4.5"
        Write-Output "Using Mesa software OpenGL from $softwareOpenGlFull"
    }

    Write-Output "SMOKE stage: install and start N-1 Normal"
    Invoke-MsiInstall -MsiPath $previousNormalFull -LogPath (Join-Path $script:LogDir "install-previous-normal.log") -Operation "install Previous Normal"
    Assert-InstalledPayload -ExpectedHash $payloadHashes.PreviousNormal -ExpectedVersion $ExpectedPreviousVersion -Label "Previous Normal" -ExePath $installedExe
    if ($null -ne $softwareOpenGlFull) { Install-SoftwareOpenGl -SourceDir $softwareOpenGlFull -InstallExe $installedExe }
    $previousProcess = Start-Launcher -ExePath $installedExe -Arguments @("--background", "--offline") -Label "previous-normal"
    [void](Wait-ForIpc -Process $previousProcess -Label "Previous Normal")
    if (-not (Test-SmokeSentinel -DataDir $dataDir -Sentinel $sentinel)) { throw "Previous Normal lost the state sentinel." }

    Write-Output "SMOKE stage: install Current Normal while N-1 is running"
    Invoke-MsiInstall -MsiPath $currentNormalFull -LogPath (Join-Path $script:LogDir "install-current-normal.log") -Operation "install Current Normal"
    Assert-InstalledPayload -ExpectedHash $payloadHashes.CurrentNormal -ExpectedVersion $ExpectedCurrentVersion -Label "Current Normal" -ExePath $installedExe
    if ($null -ne $softwareOpenGlFull) { Install-SoftwareOpenGl -SourceDir $softwareOpenGlFull -InstallExe $installedExe }
    Invoke-CleanQuit -ExePath $installedExe -Process $previousProcess -Label "Previous Normal"

    Write-Output "SMOKE stage: start Current and prove second-process reopen"
    $currentProcess = Start-Launcher -ExePath $installedExe -Arguments @("--background", "--offline") -Label "current-normal"
    [void](Wait-ForIpc -Process $currentProcess -Label "Current Normal")
    $currentWindow = Wait-ForMainWindow -Process $currentProcess -Visible $false -Label "Current Normal"
    $reopenProcess = Start-Launcher -ExePath $installedExe -Arguments @("--offline") -Label "current-reopen"
    Wait-ForProcessExit -Process $reopenProcess -Label "Current second-process activation"
    Wait-ForVisibleHandle -Process $currentProcess -Window $currentWindow -Label "Current Normal"
    if (-not (Test-SmokeSentinel -DataDir $dataDir -Sentinel $sentinel)) { throw "Current lost the state sentinel." }

    Write-Output "SMOKE stage: install N-1 Rollback while Current is running"
    Invoke-MsiInstall -MsiPath $previousRollbackFull -LogPath (Join-Path $script:LogDir "install-previous-rollback.log") -Operation "install Previous Rollback"
    Assert-InstalledPayload -ExpectedHash $payloadHashes.PreviousRollback -ExpectedVersion $ExpectedPreviousVersion -Label "Previous Rollback" -ExePath $installedExe
    if ($null -ne $softwareOpenGlFull) { Install-SoftwareOpenGl -SourceDir $softwareOpenGlFull -InstallExe $installedExe }
    Invoke-CleanQuit -ExePath $installedExe -Process $currentProcess -Label "Current Normal"

    Write-Output "SMOKE stage: start and verify Previous Rollback"
    $rollbackProcess = Start-Launcher -ExePath $installedExe -Arguments @("--offline") -Label "previous-rollback"
    [void](Wait-ForIpc -Process $rollbackProcess -Label "Previous Rollback")
    [void](Wait-ForMainWindow -Process $rollbackProcess -Visible $true -Label "Previous Rollback")
    if (-not (Test-SmokeSentinel -DataDir $dataDir -Sentinel $sentinel)) { throw "Previous Rollback lost the state sentinel." }
    Invoke-CleanQuit -ExePath $installedExe -Process $rollbackProcess -Label "Previous Rollback"

    Write-Output "PASS: real-process N-1 Normal -> Current Normal -> N-1 Rollback smoke completed."
    $succeeded = $true
} catch {
    Write-Host "SMOKE FAILED: $($_.Exception.Message)"
    if ($null -ne $failureScreenshot) { Capture-FailureScreenshot -Path $failureScreenshot }
    throw
} finally {
    if ($script:OwnedProcesses.Count -gt 0) {
        $primary = $script:OwnedProcesses | Where-Object { -not $_.HasExited } | Select-Object -First 1
        if ($null -ne $primary) {
            try {
                $cleanupQuit = Start-Launcher -ExePath $installedExe -Arguments @("--quit") -Label "cleanup-quit"
                [void]$cleanupQuit.WaitForExit(15000)
            } catch {
                Write-Warning "Graceful smoke cleanup quit failed: $($_.Exception.Message)"
            }
        }
        foreach ($process in $script:OwnedProcesses) {
            try {
                if (-not $process.HasExited) { $process.Kill(); [void]$process.WaitForExit(5000) }
            } catch { }
        }
    }
    foreach ($entry in $script:LogWriters) {
        try {
            if (-not $entry[3].Wait(5000)) { Write-Warning "Timed out finalizing captured stdout." }
        } catch { Write-Warning "Could not finalize captured stdout: $($_.Exception.Message)" }
        try {
            if (-not $entry[4].Wait(5000)) { Write-Warning "Timed out finalizing captured stderr." }
        } catch { Write-Warning "Could not finalize captured stderr: $($_.Exception.Message)" }
        try { $entry[1].Dispose() } catch { }
        try { $entry[2].Dispose() } catch { }
    }
    foreach ($process in $script:OwnedProcesses) { try { $process.Dispose() } catch { } }
    if ($null -ne $softwareOpenGlFull) {
        foreach ($name in $softwareGlNames) {
            $previous = $previousSoftwareGl[$name]
            if ([string]::IsNullOrEmpty($previous)) {
                Remove-Item -LiteralPath "Env:$name" -ErrorAction SilentlyContinue
            } else {
                [Environment]::SetEnvironmentVariable($name, $previous, "Process")
            }
        }
    }
    [Environment]::SetEnvironmentVariable("XINGHE_DATA_DIR", $previousDataDir, "Process")
    if ($transcriptStarted) { try { Stop-Transcript | Out-Null } catch { } }
    if ($succeeded) {
        Write-Output "Smoke logs retained at $script:RunDir"
    } else {
        Write-Warning "Smoke diagnostics retained at $script:RunDir"
    }
}
