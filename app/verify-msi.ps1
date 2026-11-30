[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$MsiPath,
    [Parameter(Mandatory = $true)]
    [string]$ExpectedVersion,
    [Parameter(Mandatory = $true)]
    [ValidateSet("Normal", "Rollback")]
    [string]$Intent,
    [string]$WixCache = (Join-Path $env:LOCALAPPDATA "XingheBuildTools")
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$repositoryRoot = Split-Path -Parent $PSScriptRoot
$expectedUpgradeCode = "{CA57A217-82E7-4C05-BE41-A070B8FDD745}"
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

function Assert-Equal {
    param(
        [Parameter(Mandatory = $true)]
        [AllowEmptyString()]
        [string]$Actual,
        [Parameter(Mandatory = $true)]
        [AllowEmptyString()]
        [string]$Expected,
        [Parameter(Mandatory = $true)]
        [string]$Message
    )

    if (-not [string]::Equals($Actual, $Expected, [StringComparison]::Ordinal)) {
        throw "$Message Expected '$Expected', actual '$Actual'."
    }
}

function Normalize-Guid {
    param(
        [Parameter(Mandatory = $true)]
        [AllowEmptyString()]
        [string]$Value
    )

    $text = $Value.Trim()
    if ($text.Length -ge 2 -and $text.StartsWith("{") -and $text.EndsWith("}")) {
        $text = $text.Substring(1, $text.Length - 2)
    }
    $parsed = [Guid]::Parse($text)
    return "{" + $parsed.ToString().ToUpperInvariant() + "}"
}

function Release-ComObject {
    param([object]$ComObject)

    if ($null -ne $ComObject) {
        [void][Runtime.InteropServices.Marshal]::ReleaseComObject($ComObject)
    }
}

function Read-MsiContract {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Path
    )

    $installer = New-Object -ComObject WindowsInstaller.Installer
    $database = $null
    $view = $null
    try {
        # msiOpenDatabaseModeReadOnly = 0. No transaction or commit is used.
        $database = $installer.OpenDatabase($Path, 0)
        $properties = @{}
        $view = $database.OpenView('SELECT `Property`, `Value` FROM `Property` WHERE `Property` = ''ProductVersion'' OR `Property` = ''ProductCode'' OR `Property` = ''UpgradeCode''')
        [void]$view.Execute()
        while ($null -ne ($record = $view.Fetch())) {
            $properties[$record.StringData(1)] = $record.StringData(2)
        }
        [void]$view.Close()
        $view = $null

        $conditions = New-Object System.Collections.Generic.List[string]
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
                if ($condition.Length -gt 0) {
                    [void]$conditions.Add($condition)
                }
            }
            [void]$view.Close()
            $view = $null
        }

        $downgradeConditions = @($conditions | Where-Object { $_ -like "*WIX_DOWNGRADE_DETECTED*" })
        return [pscustomobject]@{
            ProductVersion = $properties["ProductVersion"]
            ProductCode = $properties["ProductCode"]
            UpgradeCode = $properties["UpgradeCode"]
            DowngradeConditions = $downgradeConditions
        }
    } finally {
        if ($null -ne $view) {
            try { $view.Close() } catch { }
        }
        Release-ComObject $view
        Release-ComObject $database
        Release-ComObject $installer
    }
}

$msiFullPath = Resolve-FullPath -Path $MsiPath -BasePath $repositoryRoot
$wixCacheFullPath = Resolve-FullPath -Path $WixCache -BasePath $repositoryRoot
$compiledExe = Join-Path $PSScriptRoot "target/x86_64-pc-windows-msvc/release/xinghe-launcher.exe"

$expectedSuffix = if ($Intent -eq "Rollback") { "-rollback" } else { "" }
$otherSuffix = if ($Intent -eq "Rollback") { "" } else { "-rollback" }
$otherIntent = if ($Intent -eq "Rollback") { "Normal" } else { "Rollback" }
$expectedName = "xinghe-launcher-windows-x64-$ExpectedVersion$expectedSuffix.msi"
$otherName = "xinghe-launcher-windows-x64-$ExpectedVersion$otherSuffix.msi"

Assert-Equal -Actual ([IO.Path]::GetFileName($msiFullPath)) -Expected $expectedName -Message "$Intent MSI filename does not match the public convention."
if (-not (Test-Path -LiteralPath $msiFullPath -PathType Leaf)) {
    throw "MSI not found: $msiFullPath"
}

$wixZip = Join-Path $wixCacheFullPath "wix314-binaries.zip"
$dark = Join-Path $wixCacheFullPath "wix314/dark.exe"
if (-not (Test-Path -LiteralPath $wixZip -PathType Leaf)) {
    throw "Verified local WiX archive not found: $wixZip"
}
$archiveHash = (Get-FileHash -LiteralPath $wixZip -Algorithm SHA256).Hash.ToLowerInvariant()
Assert-Equal -Actual $archiveHash -Expected $wixZipSha256 -Message "WiX archive SHA256 mismatch."
if (-not (Test-Path -LiteralPath $dark -PathType Leaf)) {
    throw "WiX dark.exe not found: $dark"
}
if (-not (Test-Path -LiteralPath $compiledExe -PathType Leaf)) {
    throw "Compiled launcher not found: $compiledExe"
}
$compiledHash = (Get-FileHash -LiteralPath $compiledExe -Algorithm SHA256).Hash.ToLowerInvariant()

$contract = Read-MsiContract -Path $msiFullPath
Write-Output "$Intent ProductVersion: $($contract.ProductVersion)"
Write-Output "$Intent ProductCode: $($contract.ProductCode)"
Write-Output "$Intent UpgradeCode: $($contract.UpgradeCode)"
if ($contract.DowngradeConditions.Count -eq 0) {
    Write-Output "$Intent LaunchCondition downgrade conditions: (none)"
} else {
    Write-Output "$Intent LaunchCondition downgrade conditions: $($contract.DowngradeConditions -join '; ')"
}

Assert-Equal -Actual ([string]$contract.ProductVersion) -Expected $ExpectedVersion -Message "$Intent ProductVersion does not match Cargo."
Assert-Equal -Actual (Normalize-Guid -Value $contract.UpgradeCode) -Expected $expectedUpgradeCode -Message "$Intent UpgradeCode changed."
if ($Intent -eq "Normal") {
    if ($contract.DowngradeConditions -cnotcontains "NOT WIX_DOWNGRADE_DETECTED") {
        throw "Normal MSI must contain LaunchCondition 'NOT WIX_DOWNGRADE_DETECTED'."
    }
} else {
    if ($contract.DowngradeConditions.Count -ne 0) {
        throw "Rollback MSI must omit WIX_DOWNGRADE_DETECTED from LaunchCondition."
    }
}

$otherMsi = Join-Path (Split-Path -Parent $msiFullPath) $otherName
Assert-Equal -Actual ([IO.Path]::GetFileName($otherMsi)) -Expected $otherName -Message "$otherIntent paired MSI filename does not match the public convention."
if (-not (Test-Path -LiteralPath $otherMsi -PathType Leaf)) {
    throw "Paired $otherIntent MSI not found: $otherMsi"
}
$otherContract = Read-MsiContract -Path $otherMsi
Write-Output "$otherIntent ProductVersion: $($otherContract.ProductVersion)"
Write-Output "$otherIntent ProductCode: $($otherContract.ProductCode)"
Write-Output "$otherIntent UpgradeCode: $($otherContract.UpgradeCode)"
Assert-Equal -Actual ([string]$otherContract.ProductVersion) -Expected $ExpectedVersion -Message "$otherIntent ProductVersion does not match Cargo."
Assert-Equal -Actual (Normalize-Guid -Value $otherContract.UpgradeCode) -Expected $expectedUpgradeCode -Message "$otherIntent UpgradeCode changed."
$productCode = Normalize-Guid -Value $contract.ProductCode
$otherProductCode = Normalize-Guid -Value $otherContract.ProductCode
if ($productCode -eq $otherProductCode) {
    throw "Normal and Rollback ProductCodes must differ; both are $productCode."
}
Write-Output "Pair ProductCodes distinct: $productCode <> $otherProductCode"

$tempDir = Join-Path ([IO.Path]::GetTempPath()) ("xinghe-msi-verify-" + [Guid]::NewGuid().ToString("N"))
$createdTempDir = $false
$previousWixTemp = [Environment]::GetEnvironmentVariable("WIX_TEMP", "Process")
try {
    New-Item -ItemType Directory -Path $tempDir | Out-Null
    $createdTempDir = $true
    [Environment]::SetEnvironmentVariable("WIX_TEMP", $tempDir, "Process")
    $decompiledSource = Join-Path $tempDir "extracted.wxs"
    & $dark -nologo -x $tempDir -o $decompiledSource $msiFullPath
    if ($LASTEXITCODE -ne 0) {
        throw "dark.exe failed with exit code $LASTEXITCODE"
    }

    $payloads = @(Get-ChildItem -LiteralPath $tempDir -Filter "exe0" -File -Recurse)
    if ($payloads.Count -ne 1) {
        throw "Expected exactly one extracted WiX exe0 payload, found $($payloads.Count)."
    }
    $payloadHash = (Get-FileHash -LiteralPath $payloads[0].FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    Write-Output "$Intent payload SHA256: $payloadHash"
    Write-Output "Compiled EXE SHA256: $compiledHash"
    Assert-Equal -Actual $payloadHash -Expected $compiledHash -Message "$Intent payload does not match the compiled EXE."
} finally {
    [Environment]::SetEnvironmentVariable("WIX_TEMP", $previousWixTemp, "Process")
    if ($createdTempDir -and (Test-Path -LiteralPath $tempDir)) {
        Remove-Item -LiteralPath $tempDir -Recurse -Force
    }
}

Write-Output "PASS: $Intent MSI identity, downgrade policy, pair identity, filename, and payload assertions passed."
