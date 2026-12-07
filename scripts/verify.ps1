[CmdletBinding()]
param(
    [switch]$Full,
    [switch]$KeepTarget,
    [switch]$CleanOrphans
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
Push-Location $RepoRoot

function Invoke-Step {
    param(
        [Parameter(Mandatory = $true)][string]$Label,
        [Parameter(Mandatory = $true)][scriptblock]$Action
    )
    Write-Host "`n==> $Label" -ForegroundColor Cyan
    & $Action
    if ($LASTEXITCODE -ne 0) {
        throw "Step failed ($Label) with exit code $LASTEXITCODE"
    }
}

$OwnedVerifyTarget = $null
$ExplicitCargoTarget = if ($env:CARGO_TARGET_DIR) { [System.IO.Path]::GetFullPath($env:CARGO_TARGET_DIR) } else { $null }

try {
    if (Test-Path (Join-Path $RepoRoot ".git")) {
        git -C $RepoRoot config core.longpaths true
        $existingHooksPath = (git -C $RepoRoot config --get core.hooksPath 2>$null)
        if ((Test-Path (Join-Path $RepoRoot ".githooks")) -and -not $existingHooksPath) {
            git -C $RepoRoot config core.hooksPath .githooks
        }
    }
    if (-not $env:CARGO_TARGET_DIR) {
        $OwnedVerifyTarget = Join-Path $RepoRoot "target_verify"
        $env:CARGO_TARGET_DIR = $OwnedVerifyTarget
    }
    if (-not $env:COMFYVIEW_E2E_CARGO_TARGET_DIR) {
        $env:COMFYVIEW_E2E_CARGO_TARGET_DIR = $env:CARGO_TARGET_DIR
    }
    if (-not $env:COMFYVIEW_E2E_POST_M24) {
        $env:COMFYVIEW_E2E_POST_M24 = "1"
    }
    if (-not $env:SCCACHE_SERVER_PORT) {
        $env:SCCACHE_SERVER_PORT = "4231"
    }
    if (-not $env:CARGO_INCREMENTAL) {
        $env:CARGO_INCREMENTAL = "0"
    }
    if (-not $env:CARGO_BUILD_JOBS) {
        $env:CARGO_BUILD_JOBS = "4"
    }
    $CargoWrapperArgs = @()
    $hasExplicitWrapper = (Test-Path Env:CARGO_BUILD_RUSTC_WRAPPER) -and (-not [string]::IsNullOrWhiteSpace($env:CARGO_BUILD_RUSTC_WRAPPER))
    if ((-not $hasExplicitWrapper) -and (-not (Get-Command sccache -ErrorAction SilentlyContinue))) {
        $CargoWrapperArgs = @("--config", 'build.rustc-wrapper=\"\"')
    }

    Write-Host "[verify] RepoRoot=$RepoRoot"
    Write-Host "[verify] CARGO_TARGET_DIR=$($env:CARGO_TARGET_DIR) | JOBS=$($env:CARGO_BUILD_JOBS) | Full=$($Full.IsPresent) | KeepTarget=$($KeepTarget.IsPresent)"

    Invoke-Step "Repository Guardrails" {
        python -X utf8 scripts/check_guardrails.py
    }

    Invoke-Step "Rust Formatting Check (cargo fmt --all -- --check)" {
        cargo fmt --all -- --check
    }

    Invoke-Step "Cargo Clippy (--workspace --locked --all-targets)" {
        cargo clippy @CargoWrapperArgs --workspace --locked --all-targets -j $env:CARGO_BUILD_JOBS
    }

    Invoke-Step "Rust Unit Tests (comfy-core, mobile-core, prompt-engine)" {
        cargo test @CargoWrapperArgs -p comfy-core -p mobile-core -p prompt-engine --locked --lib -j $env:CARGO_BUILD_JOBS
    }

    Invoke-Step "Rust Unit Tests (comfyview-gpui --lib)" {
        cargo test @CargoWrapperArgs -p comfyview-gpui --locked --lib -j $env:CARGO_BUILD_JOBS
    }

    Invoke-Step "Rust Binary Tests (comfyview-gpui --bin)" {
        cargo test @CargoWrapperArgs -p comfyview-gpui --locked --bin comfyview-gpui -j $env:CARGO_BUILD_JOBS
    }

    Invoke-Step "Rust Standalone Tests (nas-feed)" {
        cargo test @CargoWrapperArgs -p nas-feed --locked -j $env:CARGO_BUILD_JOBS
    }

    Invoke-Step "Python ML Worker Unit Tests (tools/v3)" {
        Push-Location (Join-Path $RepoRoot "tools")
        try {
            python -X utf8 -m unittest v3.test_v3_self_improve
        } finally {
            Pop-Location
        }
    }

    Invoke-Step "E2E Harness Self-Tests & Host Session Probe" {
        python -X utf8 tests/e2e/run_e2e.py --probe-only -v
    }

    if ($Full) {
        Invoke-Step "Release Build (comfyview-gpui + nas-feed)" {
            cargo build @CargoWrapperArgs --release -p comfyview-gpui -p nas-feed --locked -j $env:CARGO_BUILD_JOBS
        }

        Invoke-Step "GPUI Live PoC Gate (--poc-verify)" {
            & (Join-Path $env:CARGO_TARGET_DIR "release\comfyview-gpui.exe") --poc-verify
        }

        Invoke-Step "Full Opaque-Box E2E Suite (Tiers 1-4)" {
            python -X utf8 tests/e2e/run_e2e.py -v
        }
    }

    Write-Host "`n[verify] ALL CHECKS PASSED." -ForegroundColor Green
} finally {
    Pop-Location
    if (-not $KeepTarget) {
        $secondaryTargets = Get-ChildItem -Path $RepoRoot -Directory -Filter "target_*" -ErrorAction SilentlyContinue
        foreach ($cand in $secondaryTargets) {
            $candFull = [System.IO.Path]::GetFullPath($cand.FullName)
            if ($ExplicitCargoTarget -and [string]::Equals($candFull, $ExplicitCargoTarget, [System.StringComparison]::OrdinalIgnoreCase)) {
                continue
            }
            $isOwned = $OwnedVerifyTarget -and [string]::Equals($candFull, [System.IO.Path]::GetFullPath($OwnedVerifyTarget), [System.StringComparison]::OrdinalIgnoreCase)
            if (-not $isOwned -and (-not $CleanOrphans)) {
                $stalePy = @'
import os, sys, time
from pathlib import Path
try:
    import msvcrt
except ImportError:
    msvcrt = None
p = Path(sys.argv[1])
subs = [p, p / 'debug', p / 'release', p / '.rustc_info.json']
newest = max((s.stat().st_mtime for s in subs if s.exists()), default=0.0)
stale = (time.time() - newest) >= 7200
unlocked = True
if msvcrt is not None:
    for lf in (p / 'debug' / '.cargo-lock', p / 'release' / '.cargo-lock'):
        if lf.is_file():
            try:
                fd = os.open(str(lf), os.O_RDWR)
                try:
                    msvcrt.locking(fd, msvcrt.LK_NBLCK, 1)
                    msvcrt.locking(fd, msvcrt.LK_UNLCK, 1)
                finally:
                    os.close(fd)
            except OSError:
                unlocked = False
print('1' if (stale and unlocked) else '0')
'@
                $isStaleIdle = python -X utf8 -c $stalePy $candFull
                if (($isStaleIdle | Out-String).Trim() -ne "1") {
                    continue
                }
            }
            python -X utf8 -c "import sys; from pathlib import Path; sys.path.insert(0, sys.argv[1]); from tests.e2e.lib.workspace import rmtree_with_retry; rmtree_with_retry(Path(sys.argv[2]))" $RepoRoot $candFull
            if ($LASTEXITCODE -eq 0 -and -not (Test-Path $candFull)) {
                Write-Host "[verify] Cleaned ephemeral target dir: $candFull" -ForegroundColor DarkGray
            } else {
                Write-Warning "[verify] Failed to remove ephemeral target dir: $candFull"
            }
        }
    }
}
