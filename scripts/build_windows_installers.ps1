[CmdletBinding()]
param(
    [ValidateSet("lightweight", "full-offline", "all")]
    [string]$Track = "all",
    [string]$Version = "",
    [string]$ExePath = "",
    [string]$ReadmePath = "",
    [string]$FullOfflineStageDir = "",
    [string]$OutputDir = "",
    [string]$IsccPath = "",
    [switch]$DiskSpanning,
    [switch]$StageOnly
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$IssPath = Join-Path $RepoRoot "installer\comfyview.iss"
$GithubMaxAssetBytes = [int64]2147483648  # 2.0 GiB

if (-not (Test-Path $IssPath)) {
    throw "Inno Setup script not found: $IssPath"
}

if ([string]::IsNullOrWhiteSpace($Version)) {
    $cargoToml = Get-Content -Path (Join-Path $RepoRoot "apps\comfyview-gpui\Cargo.toml") -Raw
    if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        throw "Could not determine version from apps\comfyview-gpui\Cargo.toml"
    }
}
$Version = $Version.TrimStart("v")

if ([string]::IsNullOrWhiteSpace($ExePath)) {
    $ExePath = Join-Path $RepoRoot "target\release\comfyview-gpui.exe"
}
if ([string]::IsNullOrWhiteSpace($ReadmePath)) {
    $ReadmePath = Join-Path $RepoRoot "README.md"
}
if ([string]::IsNullOrWhiteSpace($OutputDir)) {
    $OutputDir = Join-Path $RepoRoot "dist\installers"
}

if (-not (Test-Path $ExePath)) {
    throw "comfyview-gpui.exe not found at: $ExePath"
}
if (-not (Test-Path $ReadmePath)) {
    throw "README.md not found at: $ReadmePath"
}

New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null
$OutputDirFull = (Resolve-Path $OutputDir).Path
$LightStageDir = Join-Path $OutputDirFull "stage-lightweight"

function Resolve-IsccExecutable {
    param([string]$Explicit)
    if (-not [string]::IsNullOrWhiteSpace($Explicit)) {
        if (Test-Path $Explicit) { return (Resolve-Path $Explicit).Path }
        throw "Explicit ISCC.exe not found: $Explicit"
    }
    if (-not [string]::IsNullOrWhiteSpace($env:ISCC_EXE) -and (Test-Path $env:ISCC_EXE)) {
        return (Resolve-Path $env:ISCC_EXE).Path
    }
    $cmd = Get-Command "ISCC.exe" -ErrorAction SilentlyContinue
    if (-not $cmd) {
        $cmd = Get-Command "iscc" -ErrorAction SilentlyContinue
    }
    if ($cmd) { return $cmd.Source }
    $candidates = @(
        "C:\Program Files (x86)\Inno Setup 6\ISCC.exe",
        "C:\Program Files\Inno Setup 6\ISCC.exe"
    )
    foreach ($cand in $candidates) {
        if (Test-Path $cand) { return $cand }
    }
    return $null
}

function Assert-AssetsUnderLimit {
    param([string]$DirPath)
    $files = Get-ChildItem -Path $DirPath -File -ErrorAction SilentlyContinue
    foreach ($f in $files) {
        if ($f.Length -ge $GithubMaxAssetBytes) {
            throw "Release asset '$($f.Name)' ($($f.Length) bytes) meets or exceeds GitHub's 2.0 GiB ($GithubMaxAssetBytes bytes) limit!"
        }
    }
}

$emitted = New-Object System.Collections.Generic.List[string]

# 1. Track 1: Lightweight staging + portable zip (+ Setup.exe when not StageOnly)
if ($Track -eq "lightweight" -or $Track -eq "all") {
    if (Test-Path $LightStageDir) {
        Remove-Item -Recurse -Force $LightStageDir
    }
    New-Item -ItemType Directory -Force -Path $LightStageDir | Out-Null
    Copy-Item -Path $ExePath -Destination (Join-Path $LightStageDir "comfyview-gpui.exe") -Force
    Copy-Item -Path $ReadmePath -Destination (Join-Path $LightStageDir "README.md") -Force

    $portableZip = Join-Path $OutputDirFull "comfyview-gpui-windows-x64.zip"
    if (Test-Path $portableZip) {
        Remove-Item -Force $portableZip
    }
    Compress-Archive -Path (Join-Path $LightStageDir "*") -DestinationPath $portableZip -Force
    $emitted.Add($portableZip)
    Write-Host "[installer] Staged Track 1 lightweight portable archive: $portableZip" -ForegroundColor Cyan
}

# 2. Track 2: Validate Full-Offline staging layout
$FullStageResolved = $null
if ($Track -eq "full-offline" -or $Track -eq "all") {
    if ([string]::IsNullOrWhiteSpace($FullOfflineStageDir)) {
        throw "FullOfflineStageDir is required when Track is '$Track'."
    }
    if (-not (Test-Path $FullOfflineStageDir)) {
        throw "FullOfflineStageDir does not exist: $FullOfflineStageDir"
    }
    $FullStageResolved = (Resolve-Path $FullOfflineStageDir).Path
    $requiredRel = @(
        "comfyview-gpui.exe",
        "README.md",
        "ai-composer\runtime\python.exe",
        "ai-composer\base_suite\best.pt",
        "ai-composer\base_suite\corpus.json",
        "ai-composer\base_suite\policy.json",
        "ai-composer\base_suite\active_meta.json",
        "ai-composer\tools\v3\ml_worker.py",
        "ai-composer\tags\danbooru.csv",
        "ai-composer\manifest.json"
    )
    foreach ($rel in $requiredRel) {
        $p = Join-Path $FullStageResolved $rel
        if (-not (Test-Path $p)) {
            throw "Full-Offline staging directory missing required file: $rel"
        }
    }
    Write-Host "[installer] Verified Track 2 Full-Offline staging directory: $FullStageResolved" -ForegroundColor Cyan
}

$IsccResolved = Resolve-IsccExecutable -Explicit $IsccPath

if ($StageOnly) {
    Assert-AssetsUnderLimit -DirPath $OutputDirFull
    $summary = @{
        ok = $true
        stage_only = $true
        track = $Track
        version = $Version
        iss_path = $IssPath
        iscc_found = [bool]($null -ne $IsccResolved)
        lightweight_stage = $LightStageDir
        full_offline_stage = $FullStageResolved
        output_dir = $OutputDirFull
        emitted = @($emitted)
    } | ConvertTo-Json -Depth 4
    Write-Output $summary
    exit 0
}

if ($null -eq $IsccResolved) {
    throw "ISCC.exe (Inno Setup 6) not found on PATH or standard install locations. Install Inno Setup 6 or pass -IsccPath / -StageOnly."
}

if ($Track -eq "lightweight" -or $Track -eq "all") {
    Write-Host "[installer] Compiling Track 1 ComfyView-Setup.exe via $IsccResolved ..." -ForegroundColor Cyan
    & $IsccResolved `
        "/DTrack=lightweight" `
        "/DAppVersion=$Version" `
        "/DSourceDir=$LightStageDir" `
        "/DOutputDir=$OutputDirFull" `
        $IssPath
    if ($LASTEXITCODE -ne 0) {
        throw "ISCC failed for Track 1 lightweight installer (exit code $LASTEXITCODE)"
    }
    $setupExe = Join-Path $OutputDirFull "ComfyView-Setup.exe"
    if (-not (Test-Path $setupExe)) {
        throw "Expected Track 1 installer missing: $setupExe"
    }
    $emitted.Add($setupExe)
}

if ($Track -eq "full-offline" -or $Track -eq "all") {
    # Automatically enable DiskSpanning if uncompressed stage exceeds 3.0 GiB or caller passes -DiskSpanning
    $stageBytes = (Get-ChildItem -Path $FullStageResolved -File -Recurse | Measure-Object -Property Length -Sum).Sum
    $useSpan = if ($DiskSpanning -or ($stageBytes -ge [int64]3221225472)) { "yes" } else { "no" }
    Write-Host "[installer] Compiling Track 2 ComfyView-Full-Offline-Setup.exe (stageBytes=$stageBytes, DiskSpanning=$useSpan) ..." -ForegroundColor Cyan
    & $IsccResolved `
        "/DTrack=full-offline" `
        "/DAppVersion=$Version" `
        "/DSourceDir=$FullStageResolved" `
        "/DOutputDir=$OutputDirFull" `
        "/DUseDiskSpanning=$useSpan" `
        $IssPath
    if ($LASTEXITCODE -ne 0) {
        throw "ISCC failed for Track 2 full-offline installer (exit code $LASTEXITCODE)"
    }
    $offlineExe = Join-Path $OutputDirFull "ComfyView-Full-Offline-Setup.exe"
    if (-not (Test-Path $offlineExe)) {
        throw "Expected Track 2 installer missing: $offlineExe"
    }
    $emitted.Add($offlineExe)
    foreach ($slice in (Get-ChildItem -Path $OutputDirFull -File -Filter "ComfyView-Full-Offline-Setup-*.bin" -ErrorAction SilentlyContinue)) {
        $emitted.Add($slice.FullName)
    }
}

Assert-AssetsUnderLimit -DirPath $OutputDirFull

$summary = @{
    ok = $true
    stage_only = $false
    track = $Track
    version = $Version
    iss_path = $IssPath
    iscc_path = $IsccResolved
    output_dir = $OutputDirFull
    emitted = @($emitted)
} | ConvertTo-Json -Depth 4
Write-Output $summary
