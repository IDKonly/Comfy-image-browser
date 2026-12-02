@echo off
setlocal
:: Set UTF-8 encoding
chcp 65001 > nul

echo [INFO] Starting ComfyView (GPUI) Release Build...

:: Check Rust / Cargo toolchain
where cargo >nul 2>nul
if %errorlevel% neq 0 (
    echo [ERROR] cargo not found. Please install Rust via rustup.
    set "EXIT_CODE=1"
    goto :maybe_pause
)

:: Run GPUI Release Build
cargo build --release -p comfyview-gpui --locked
set "EXIT_CODE=%errorlevel%"

if %EXIT_CODE% neq 0 (
    echo [ERROR] Build failed! ^(exit=%EXIT_CODE%^)
    goto :maybe_pause
)

echo [SUCCESS] Build finished successfully!
if defined CARGO_TARGET_DIR (
    echo [INFO] Binary: %CARGO_TARGET_DIR%\release\comfyview-gpui.exe
) else (
    echo [INFO] Binary: target\release\comfyview-gpui.exe
)

:maybe_pause
if not defined COMFYVIEW_NO_PAUSE goto :check_ci
if /i "%COMFYVIEW_NO_PAUSE: =%"=="1" goto :done
:check_ci
if defined CI goto :done
pause
:done
exit /b %EXIT_CODE%
