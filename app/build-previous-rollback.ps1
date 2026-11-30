[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$Tag,
    [Parameter(Mandatory = $true)]
    [string]$OutputPath,
    [string]$WixCache = (Join-Path $env:LOCALAPPDATA "XingheBuildTools")
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"
if ($null -ne (Get-Variable PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue)) {
    $PSNativeCommandUseErrorActionPreference = $false
}

$repositoryRoot = Split-Path -Parent $PSScriptRoot
$expectedUpgradeCode = "{CA57A217-82E7-4C05-BE41-A070B8FDD745}"
$wixZipUrl = "https://github.com/wixtoolset/wix3/releases/download/wix3141rtm/wix314-binaries.zip"
$wixZipSha256 = "6ac824e1642d6f7277d0ed7ea09411a508f6116ba6fae0aa5f2c7daa2ff43d31"
$targetTriple = "x86_64-pc-windows-msvc"

function Resolve-FullPath {
    param([string]$Path, [string]$BasePath)
    if ([IO.Path]::IsPathRooted($Path)) { return [IO.Path]::GetFullPath($Path) }
    return [IO.Path]::GetFullPath((Join-Path $BasePath $Path))
}

function ConvertTo-ExactStableTag {
    param([Parameter(Mandatory = $true)][AllowEmptyString()][string]$Value)
    if ($Value -cnotmatch '^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$') {
        throw "Tag must use exact no-leading-zero vMAJOR.MINOR.PATCH format; got '$Value'."
    }
    $versionText = $Value.Substring(1)
    $parsed = $null
    if (-not [Version]::TryParse($versionText, [ref]$parsed)) {
        throw "Tag '$Value' cannot be represented by System.Version."
    }
    return [pscustomobject]@{ Tag = $Value; Version = $versionText; Parsed = $parsed }
}

function Assert-Equal {
    param([string]$Actual, [string]$Expected, [string]$Message)
    if (-not [string]::Equals([string]$Actual, [string]$Expected, [StringComparison]::Ordinal)) {
        throw "$Message Expected '$Expected', actual '$Actual'."
    }
}

function Restore-EnvironmentVariable {
    param([Parameter(Mandatory = $true)][string]$Name, [AllowNull()][string]$Value)
    if ([string]::IsNullOrEmpty($Value)) {
        Remove-Item -LiteralPath "Env:$Name" -ErrorAction SilentlyContinue
    } else {
        [Environment]::SetEnvironmentVariable($Name, $Value, "Process")
    }
}

function Invoke-GitCapture {
    param([Parameter(Mandatory = $true)][string]$WorkingTree, [Parameter(Mandatory = $true)][string[]]$Arguments)
    $previousPreference = $ErrorActionPreference
    try {
        $ErrorActionPreference = "Continue"
        $output = @(& git -C $WorkingTree @Arguments 2>&1)
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $previousPreference
    }
    return [pscustomobject]@{ ExitCode = $code; Output = @($output) }
}

function Invoke-Git {
    param([Parameter(Mandatory = $true)][string]$WorkingTree, [Parameter(Mandatory = $true)][string[]]$Arguments)
    $result = Invoke-GitCapture -WorkingTree $WorkingTree -Arguments $Arguments
    if ($result.ExitCode -ne 0) {
        throw "git $($Arguments -join ' ') failed with exit code $($result.ExitCode): $($result.Output -join [Environment]::NewLine)"
    }
    return ($result.Output -join [Environment]::NewLine)
}

function Get-CargoSourceFingerprint {
    param([Parameter(Mandatory = $true)][string]$ProjectRoot)
    $files = New-Object Collections.Generic.List[string]
    foreach ($path in @((Join-Path $ProjectRoot "Cargo.toml"), (Join-Path $ProjectRoot "Cargo.lock"), (Join-Path $ProjectRoot "build.rs"))) {
        if (Test-Path -LiteralPath $path -PathType Leaf) { $files.Add($path) }
    }
    $sourceRoot = Join-Path $ProjectRoot "src"
    if (Test-Path -LiteralPath $sourceRoot -PathType Container) {
        foreach ($file in Get-ChildItem -LiteralPath $sourceRoot -File -Recurse) { $files.Add($file.FullName) }
    }
    $records = foreach ($path in ($files | Sort-Object -CaseSensitive)) {
        "$path|$((Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant())"
    }
    return ($records -join [Environment]::NewLine)
}

function Set-RollbackWixAuthoring {
    param([Parameter(Mandatory = $true)][string]$WixPath)
    $text = [IO.File]::ReadAllText($WixPath)
    $expectedUpgradeCode = 'UpgradeCode="\{?CA57A217-82E7-4C05-BE41-A070B8FDD745\}?"'
    if (-not [Regex]::IsMatch($text, $expectedUpgradeCode, [Text.RegularExpressions.RegexOptions]::CultureInvariant)) {
        throw "Temporary N-1 WiX source does not contain the fixed UpgradeCode."
    }
    $pattern = '(?ms)^(?<indent>[ \t]*)<MajorUpgrade\b[^>]*(?:/>|>.*?</MajorUpgrade>)'
    $majorUpgradeMatches = [Regex]::Matches($text, $pattern)
    $alreadyPatched = '(?ms)^[ \t]*<\?ifdef\s+AllowDowngrades\s+\?>\s*<MajorUpgrade\b[^>]*AllowDowngrades="yes"[^>]*(?:/>|>.*?</MajorUpgrade>)\s*<\?else\s*\?>\s*<MajorUpgrade\b[^>]*DowngradeErrorMessage="[^"]*"[^>]*(?:/>|>.*?</MajorUpgrade>)\s*<\?endif\s*\?>'
    if ($majorUpgradeMatches.Count -eq 2 -and $text -cmatch $alreadyPatched) { return }
    if ($majorUpgradeMatches.Count -ne 1) { throw "Expected one legacy or one already-patched conditional MajorUpgrade authoring block in temporary N-1 WiX source; found $($majorUpgradeMatches.Count) MajorUpgrade elements." }
    $newline = if ($text.Contains("`r`n")) { "`r`n" } else { "`n" }
    $indent = $majorUpgradeMatches[0].Groups["indent"].Value
    $replacement = @(
        $indent + '<?ifdef AllowDowngrades ?>'
        $indent + '    <MajorUpgrade Schedule="afterInstallInitialize" MigrateFeatures="yes" AllowDowngrades="yes" />'
        $indent + '<?else ?>'
        $indent + '    <MajorUpgrade Schedule="afterInstallInitialize" MigrateFeatures="yes" DowngradeErrorMessage="A newer version of [ProductName] is already installed. Setup will now exit." />'
        $indent + '<?endif ?>'
    ) -join $newline
    $updated = $text.Remove($majorUpgradeMatches[0].Index, $majorUpgradeMatches[0].Length).Insert($majorUpgradeMatches[0].Index, $replacement)
    [IO.File]::WriteAllText($WixPath, $updated, (New-Object Text.UTF8Encoding($false)))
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

function Release-ComObject {
    param([object]$ComObject)
    if ($null -ne $ComObject) { [void][Runtime.InteropServices.Marshal]::ReleaseComObject($ComObject) }
}

function Read-MsiContract {
    param([Parameter(Mandatory = $true)][string]$Path)
    $installer = New-Object -ComObject WindowsInstaller.Installer
    $database = $null
    $view = $null
    try {
        # Read-only database mode; no mutation or commit.
        $database = $installer.OpenDatabase($Path, 0)
        $properties = @{}
        $view = $database.OpenView('SELECT `Property`, `Value` FROM `Property` WHERE `Property` = ''ProductVersion'' OR `Property` = ''ProductCode'' OR `Property` = ''UpgradeCode''')
        [void]$view.Execute()
        while ($null -ne ($record = $view.Fetch())) { $properties[$record.StringData(1)] = $record.StringData(2) }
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

function Remove-InvocationResources {
    param(
        [Parameter(Mandatory = $true)][string]$RepositoryRoot,
        [Parameter(Mandatory = $true)][string]$WorktreePath,
        [Parameter(Mandatory = $true)][string]$TempRoot,
        [Parameter(Mandatory = $true)][bool]$WorktreeAttempted,
        [Parameter(Mandatory = $true)][bool]$CreatedTempRoot,
        [int]$RetryCount = 20,
        [int]$RetryDelayMilliseconds = 500
    )
    $errors = New-Object Collections.Generic.List[string]
    $attempts = [Math]::Max(1, $RetryCount)
    if ($WorktreeAttempted) {
        for ($attempt = 1; $attempt -le $attempts; $attempt++) {
            $removeResult = Invoke-GitCapture -WorkingTree $RepositoryRoot -Arguments @("worktree", "remove", "--force", $WorktreePath)
            if ($removeResult.ExitCode -eq 0) { break }
            if (Test-Path -LiteralPath $WorktreePath) {
                try { Remove-Item -LiteralPath $WorktreePath -Recurse -Force -ErrorAction Stop } catch { }
            }
            if ($attempt -lt $attempts -and $RetryDelayMilliseconds -gt 0) {
                Start-Sleep -Milliseconds $RetryDelayMilliseconds
            }
        }
        if (Test-Path -LiteralPath $WorktreePath) {
            [void]$errors.Add("Invocation-owned worktree path remains: $WorktreePath")
        }
        $listResult = Invoke-GitCapture -WorkingTree $RepositoryRoot -Arguments @("worktree", "list", "--porcelain")
        if ($listResult.ExitCode -ne 0) {
            [void]$errors.Add("Could not verify worktree cleanup: $($listResult.Output -join [Environment]::NewLine)")
        } else {
            $normalizedWorktreePath = $WorktreePath.Replace('\', '/')
            $registered = @($listResult.Output | Where-Object {
                $_ -ceq "worktree $WorktreePath" -or $_ -ceq "worktree $normalizedWorktreePath"
            }).Count -ne 0
            if ($registered) {
                $pruneResult = Invoke-GitCapture -WorkingTree $RepositoryRoot -Arguments @("worktree", "prune")
                if ($pruneResult.ExitCode -ne 0) {
                    [void]$errors.Add("Could not prune invocation-owned worktree registration: $WorktreePath")
                } else {
                    $listResult = Invoke-GitCapture -WorkingTree $RepositoryRoot -Arguments @("worktree", "list", "--porcelain")
                    if ($listResult.ExitCode -ne 0) {
                        [void]$errors.Add("Could not reverify worktree cleanup: $($listResult.Output -join [Environment]::NewLine)")
                    } elseif (@($listResult.Output | Where-Object {
                        $_ -ceq "worktree $WorktreePath" -or $_ -ceq "worktree $normalizedWorktreePath"
                    }).Count -ne 0) {
                        [void]$errors.Add("Invocation-owned worktree registration remains: $WorktreePath")
                    }
                }
            }
        }
    }
    if ($CreatedTempRoot -and (Test-Path -LiteralPath $TempRoot)) {
        for ($attempt = 1; $attempt -le $attempts; $attempt++) {
            try {
                Remove-Item -LiteralPath $TempRoot -Recurse -Force -ErrorAction Stop
                break
            } catch {
                if ($attempt -lt $attempts -and $RetryDelayMilliseconds -gt 0) {
                    Start-Sleep -Milliseconds $RetryDelayMilliseconds
                }
            }
        }
        if (Test-Path -LiteralPath $TempRoot) {
            [void]$errors.Add("Invocation-owned temp root remains: $TempRoot")
        }
    }
    return @($errors)
}

$tagIdentity = ConvertTo-ExactStableTag -Value $Tag
$version = $tagIdentity.Version
$expectedFilename = "xinghe-launcher-windows-x64-$version-rollback.msi"
$outputFullPath = Resolve-FullPath -Path $OutputPath -BasePath $repositoryRoot
$wixCacheFullPath = Resolve-FullPath -Path $WixCache -BasePath $repositoryRoot
if (-not [string]::Equals([IO.Path]::GetFileName($outputFullPath), $expectedFilename, [StringComparison]::Ordinal)) {
    throw "OutputPath filename must be exactly '$expectedFilename'."
}
if (Test-Path -LiteralPath $outputFullPath) { throw "OutputPath already exists; refusing to replace it: $outputFullPath" }
$tagCommit = Invoke-Git -WorkingTree $repositoryRoot -Arguments @("rev-parse", "--verify", "refs/tags/$Tag^{commit}")
if ($tagCommit -notmatch '^[0-9a-fA-F]{40,64}$') { throw "Tag '$Tag' did not resolve to one exact commit." }

$tempRoot = Join-Path ([IO.Path]::GetTempPath()) ("xinghe-previous-rollback-" + [Guid]::NewGuid().ToString("N"))
$worktreePath = Join-Path $tempRoot "worktree"
$createdTempRoot = $false
$worktreeAttempted = $false
$previousCargoOffline = [Environment]::GetEnvironmentVariable("CARGO_NET_OFFLINE", "Process")
$previousCargoTargetDir = [Environment]::GetEnvironmentVariable("CARGO_TARGET_DIR", "Process")
$previousWixTemp = [Environment]::GetEnvironmentVariable("WIX_TEMP", "Process")
$primaryError = $null

try {
    New-Item -ItemType Directory -Path $tempRoot | Out-Null
    $createdTempRoot = $true
    Write-Output "Creating detached worktree for exact tag $Tag at $worktreePath"
    $worktreeAttempted = $true
    Invoke-Git -WorkingTree $repositoryRoot -Arguments @("worktree", "add", "--detach", $worktreePath, $tagCommit) | Out-Null
    $resolvedCommit = Invoke-Git -WorkingTree $worktreePath -Arguments @("rev-parse", "HEAD")
    Assert-Equal -Actual $resolvedCommit -Expected $tagCommit -Message "Detached N-1 worktree is not at the exact requested tag."
    $status = Invoke-Git -WorkingTree $worktreePath -Arguments @("status", "--porcelain")
    if (-not [string]::IsNullOrWhiteSpace($status)) { throw "Detached N-1 worktree was not clean before authoring." }

    $projectRoot = Join-Path $worktreePath "app"
    $manifest = Join-Path $projectRoot "Cargo.toml"
    $wixSource = Join-Path $projectRoot "wix/main.wxs"
    if (-not (Test-Path -LiteralPath $manifest -PathType Leaf)) { throw "N-1 Cargo manifest is missing: $manifest" }
    if (-not (Test-Path -LiteralPath $wixSource -PathType Leaf)) { throw "N-1 WiX source is missing: $wixSource" }
    $cargoFingerprintBefore = Get-CargoSourceFingerprint -ProjectRoot $projectRoot
    Set-RollbackWixAuthoring -WixPath $wixSource

    Write-Output "Provisioning pinned WiX 3.14.1"
    $wixDir = Join-Path $wixCacheFullPath "wix314"
    $wixZip = Join-Path $wixCacheFullPath "wix314-binaries.zip"
    if (-not (Test-Path -LiteralPath $wixCacheFullPath -PathType Container)) {
        New-Item -ItemType Directory -Path $wixCacheFullPath | Out-Null
    }
    if (-not (Test-Path -LiteralPath $wixZip -PathType Leaf)) {
        Invoke-WebRequest -UseBasicParsing -Uri $wixZipUrl -OutFile $wixZip
    }
    Assert-Equal -Actual (Get-FileHash -LiteralPath $wixZip -Algorithm SHA256).Hash.ToLowerInvariant() -Expected $wixZipSha256 -Message "WiX archive SHA-256 mismatch."
    $requiredWixTools = @("candle.exe", "light.exe", "dark.exe")
    $missingWixTools = @($requiredWixTools | Where-Object { -not (Test-Path -LiteralPath (Join-Path $wixDir $_) -PathType Leaf) })
    if ($missingWixTools.Count -gt 0) { Expand-Archive -LiteralPath $wixZip -DestinationPath $wixDir -Force }
    foreach ($tool in $requiredWixTools) {
        if (-not (Test-Path -LiteralPath (Join-Path $wixDir $tool) -PathType Leaf)) { throw "Verified WiX tool not found: $(Join-Path $wixDir $tool)" }
    }
    if (-not (Get-Command cargo-wix -ErrorAction SilentlyContinue)) {
        throw "cargo-wix 0.3.9 is required. Run: cargo install cargo-wix --version 0.3.9 --locked"
    }

    # Fetch before enabling offline mode; the temporary target never changes the shared checkout.
    $env:CARGO_NET_OFFLINE = "false"
    Write-Output "Caching exact N-1 dependencies with cargo fetch --locked"
    & cargo fetch --locked --manifest-path $manifest
    if ($LASTEXITCODE -ne 0) { throw "cargo fetch --locked failed with exit code $LASTEXITCODE." }
    $env:CARGO_NET_OFFLINE = "true"
    # cargo-wix derives CargoTargetDir from this and main.wxs reaches app/assets via its parent.
    $env:CARGO_TARGET_DIR = Join-Path $projectRoot "target"

    $metadataOutput = & cargo metadata --no-deps --format-version 1 --manifest-path $manifest
    if ($LASTEXITCODE -ne 0) { throw "cargo metadata failed with exit code $LASTEXITCODE." }
    $metadata = ($metadataOutput -join [Environment]::NewLine) | ConvertFrom-Json
    $packages = @($metadata.packages | Where-Object { $_.name -eq "xinghe-launcher" })
    if ($packages.Count -ne 1) { throw "Expected exactly one xinghe-launcher package; found $($packages.Count)." }
    Assert-Equal -Actual ([string]$packages[0].version) -Expected $version -Message "N-1 Cargo package version does not match the exact tag."

    Write-Output "Building N-1 EXE exactly once"
    & cargo build --locked --release --manifest-path $manifest --target $targetTriple --bin xinghe-launcher
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE." }
    $targetBinDir = Join-Path $env:CARGO_TARGET_DIR "$targetTriple/release"
    $compiledExe = Join-Path $targetBinDir "xinghe-launcher.exe"
    if (-not (Test-Path -LiteralPath $compiledExe -PathType Leaf)) { throw "Compiled N-1 EXE not found: $compiledExe" }
    $compiledHash = (Get-FileHash -LiteralPath $compiledExe -Algorithm SHA256).Hash.ToLowerInvariant()

    $wixTargetDir = Join-Path $projectRoot "target/wix"
    if (Test-Path -LiteralPath $wixTargetDir -PathType Container) {
        Get-ChildItem -LiteralPath $wixTargetDir -Filter "*.wixobj" -File -Force | ForEach-Object { Remove-Item -LiteralPath $_.FullName -Force }
    }
    $builtMsi = Join-Path $tempRoot $expectedFilename
    $wixArguments = @(
        "wix", $manifest,
        "--bin-path", $wixDir,
        "--nocapture",
        "--no-build",
        "--target", $targetTriple,
        "--target-bin-dir", $targetBinDir,
        "--output", $builtMsi,
        "--compiler-arg", "-dAllowDowngrades=yes"
    )
    Write-Output "Linking N-1 Rollback with -dAllowDowngrades=yes"
    & cargo @wixArguments
    if ($LASTEXITCODE -ne 0) { throw "cargo wix Rollback link failed with exit code $LASTEXITCODE." }
    if (-not (Test-Path -LiteralPath $builtMsi -PathType Leaf)) { throw "N-1 Rollback MSI not found: $builtMsi" }

    $contract = Read-MsiContract -Path $builtMsi
    Assert-Equal -Actual ([string]$contract.ProductVersion) -Expected $version -Message "N-1 Rollback ProductVersion mismatch."
    Assert-Equal -Actual (Normalize-Guid -Value $contract.UpgradeCode) -Expected $expectedUpgradeCode -Message "N-1 Rollback UpgradeCode changed."
    if ($contract.DowngradeConditions.Count -ne 0) { throw "N-1 Rollback must omit WIX_DOWNGRADE_DETECTED from LaunchCondition." }
    if ([string]::IsNullOrWhiteSpace([string]$contract.ProductCode)) { throw "N-1 Rollback ProductCode is empty." }

    $extractionDir = Join-Path $tempRoot "extracted"
    New-Item -ItemType Directory -Path $extractionDir | Out-Null
    [Environment]::SetEnvironmentVariable("WIX_TEMP", $extractionDir, "Process")
    $decompiledSource = Join-Path $extractionDir "extracted.wxs"
    $dark = Join-Path $wixDir "dark.exe"
    $darkLog = Join-Path $tempRoot "dark.log"
    $previousPreference = $ErrorActionPreference
    try {
        $ErrorActionPreference = "Continue"
        & $dark -nologo -x $extractionDir -o $decompiledSource $builtMsi *> $darkLog
        $darkExitCode = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $previousPreference
    }
    if ($darkExitCode -ne 0) { throw "dark.exe failed with exit code $darkExitCode; see $darkLog." }
    $payloads = @(Get-ChildItem -LiteralPath $extractionDir -Filter "exe0" -File -Recurse)
    if ($payloads.Count -ne 1) { throw "Expected exactly one N-1 Rollback WiX exe0 payload; found $($payloads.Count)." }
    $payloadHash = (Get-FileHash -LiteralPath $payloads[0].FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    Assert-Equal -Actual $payloadHash -Expected $compiledHash -Message "N-1 Rollback payload does not match the temporary EXE."
    $cargoFingerprintAfter = Get-CargoSourceFingerprint -ProjectRoot $projectRoot
    Assert-Equal -Actual $cargoFingerprintAfter -Expected $cargoFingerprintBefore -Message "N-1 Cargo source/version changed during the build."

    $outputParent = Split-Path -Parent $outputFullPath
    if (-not (Test-Path -LiteralPath $outputParent -PathType Container)) { New-Item -ItemType Directory -Path $outputParent -Force | Out-Null }
    [IO.File]::Copy($builtMsi, $outputFullPath, $false)
    $outputHash = (Get-FileHash -LiteralPath $outputFullPath -Algorithm SHA256).Hash.ToLowerInvariant()
    Write-Output "PASS: N-1 Rollback ProductVersion=$version UpgradeCode=$expectedUpgradeCode payload SHA256=$payloadHash"
    Write-Output "ROLLBACK_MSI=$outputFullPath"
    Write-Output "ROLLBACK_SHA256=$outputHash"
} catch {
    $primaryError = $_
}
try {
    [GC]::Collect()
    [GC]::WaitForPendingFinalizers()
    try {
        $cleanupErrors = @(Remove-InvocationResources `
            -RepositoryRoot $repositoryRoot `
            -WorktreePath $worktreePath `
            -TempRoot $tempRoot `
            -WorktreeAttempted $worktreeAttempted `
            -CreatedTempRoot $createdTempRoot)
    } catch {
        $cleanupErrors = @("Cleanup helper failed: $($_.Exception.Message)")
    }
    if ($null -ne $primaryError) {
        if ($cleanupErrors.Count -gt 0) {
            throw "N-1 Rollback build failed: $($primaryError.Exception.Message) Cleanup also failed: $($cleanupErrors -join ' ')"
        }
        throw $primaryError
    }
    if ($cleanupErrors.Count -gt 0) {
        throw "N-1 Rollback cleanup failed: $($cleanupErrors -join ' ')"
    }
} finally {
    Restore-EnvironmentVariable -Name "CARGO_NET_OFFLINE" -Value $previousCargoOffline
    Restore-EnvironmentVariable -Name "CARGO_TARGET_DIR" -Value $previousCargoTargetDir
    Restore-EnvironmentVariable -Name "WIX_TEMP" -Value $previousWixTemp
}
