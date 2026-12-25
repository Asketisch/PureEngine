<#
.SYNOPSIS
Local self-compiled Cocos-style PureEngine simulator builder for Windows.
Computes a SHA256 fingerprint over engine Rust sources only (Cargo.toml, Cargo.lock,
crates/*/Cargo.toml, crates/*/src/**) and skips rebuilding when unchanged.
#>
[CmdletBinding()]
param(
    [string]$Target = "",
    [switch]$Dev,
    [switch]$Release,
    [switch]$DynamicLinking,
    [switch]$Force,
    [string]$Out = ""
)

$ErrorActionPreference = "Stop"
$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
Push-Location $RepoRoot

try {
    if ($Dev -and $Release) {
        throw "Specify either -Dev or -Release, not both."
    }
    $Profile = if ($Dev) { "dev" } else { "release" }

    $HostLine = (rustc -vV) | Where-Object { $_ -like "host:*" } | Select-Object -First 1
    $HostTriple = ($HostLine -replace "^host:\s*", "").Trim()
    if ([string]::IsNullOrWhiteSpace($Target)) {
        $Target = $HostTriple
    }
    if ([string]::IsNullOrWhiteSpace($Out)) {
        $Out = Join-Path $RepoRoot "dist\simulator\$Target"
    }

    function Get-TextSha256([string]$Text) {
        $sha = [System.Security.Cryptography.SHA256]::Create()
        try {
            $bytes = [System.Text.Encoding]::UTF8.GetBytes($Text)
            $hash = $sha.ComputeHash($bytes)
            return ([System.BitConverter]::ToString($hash)).Replace("-", "").ToLowerInvariant()
        } finally {
            $sha.Dispose()
        }
    }

    $Files = New-Object System.Collections.Generic.List[string]
    if (Test-Path "Cargo.toml") { $Files.Add("Cargo.toml") }
    if (Test-Path "Cargo.lock") { $Files.Add("Cargo.lock") }
    Get-ChildItem -Path "crates" -Filter "Cargo.toml" -File -Recurse |
        Where-Object { $_.FullName -match "[\\/]crates[\\/][^\\/]+[\\/]Cargo\.toml$" } |
        ForEach-Object { $Files.Add($_.FullName.Substring($RepoRoot.Length + 1).Replace("\", "/")) }
    Get-ChildItem -Path "crates" -File -Recurse |
        Where-Object { $_.FullName -match "[\\/]crates[\\/][^\\/]+[\\/]src[\\/]" } |
        ForEach-Object { $Files.Add($_.FullName.Substring($RepoRoot.Length + 1).Replace("\", "/")) }

    $Sorted = $Files | Sort-Object -Unique
    $DynamicFlag = if ($DynamicLinking) { "true" } else { "false" }
    $Builder = New-Object System.Text.StringBuilder
    [void]$Builder.AppendLine("target=$Target")
    [void]$Builder.AppendLine("profile=$Profile")
    [void]$Builder.AppendLine("dynamic_linking=$DynamicFlag")
    foreach ($Rel in $Sorted) {
        $Hash = (Get-FileHash -Path (Join-Path $RepoRoot $Rel) -Algorithm SHA256).Hash.ToLowerInvariant()
        [void]$Builder.AppendLine("file=$Rel")
        [void]$Builder.AppendLine($Hash)
    }
    $Fingerprint = Get-TextSha256 $Builder.ToString()

    $BinName = if ($Target -like "*windows*") { "pure-simulator.exe" } else { "pure-simulator" }
    $OutBin = Join-Path $Out $BinName
    $FpFile = Join-Path $Out "fingerprint.txt"
    $ExpectedFp = "target=$Target`nprofile=$Profile`ndynamic_linking=$DynamicFlag`nfingerprint=$Fingerprint"

    if (-not $Force -and (Test-Path $OutBin) -and (Test-Path $FpFile)) {
        $ActualFp = (Get-Content -Raw $FpFile).Trim()
        if ($ActualFp -eq $ExpectedFp) {
            Write-Host "Simulator is up to date (engine unchanged), skipping build: $OutBin"
            exit 0
        }
    }

    $CargoArgs = @("build", "-p", "pureengine_cli", "--bin", "pure-simulator")
    $ProfileDir = "debug"
    if ($Profile -eq "release") {
        $CargoArgs += "--release"
        $ProfileDir = "release"
    }
    if ($Target -ne $HostTriple) {
        $CargoArgs += @("--target", $Target)
        $BuiltBin = Join-Path $RepoRoot "target\$Target\$ProfileDir\$BinName"
    } else {
        $BuiltBin = Join-Path $RepoRoot "target\$ProfileDir\$BinName"
    }
    if ($DynamicLinking) {
        $CargoArgs += @("--features", "pureengine_cli/dynamic-linking")
        Write-Warning "-DynamicLinking is intended for local dev engine iteration; output depends on target/ shared libs."
    }

    Write-Host "Building $BinName ($Target, $Profile)..."
    & cargo @CargoArgs
    if ($LASTEXITCODE -ne 0) {
        exit $LASTEXITCODE
    }

    New-Item -ItemType Directory -Force -Path $Out | Out-Null
    Copy-Item -Force $BuiltBin $OutBin
    Set-Content -Path $FpFile -Value $ExpectedFp -NoNewline
    Write-Host "Wrote simulator: $OutBin"
} finally {
    Pop-Location
}
