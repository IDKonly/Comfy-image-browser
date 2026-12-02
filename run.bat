@echo off
setlocal
:: UTF-8 설정 (한글 깨짐 방지)
chcp 65001 > nul

echo [INFO] ComfyView (GPUI) 시작 중...

:: 환경 체크
where cargo >nul 2>nul
if %errorlevel% neq 0 (
    echo [ERROR] cargo가 설치되어 있지 않습니다. Rust^(rustup^)를 설치해주세요.
    set "EXIT_CODE=1"
    goto :maybe_pause
)

echo [INFO] GPUI 네이티브 앱 실행 (cargo run --release -p comfyview-gpui --locked)...
cargo run --release -p comfyview-gpui --locked -- %*
set "EXIT_CODE=%errorlevel%"

if %EXIT_CODE% neq 0 (
    echo [ERROR] 프로그램 실행 중 오류가 발생했습니다. ^(exit=%EXIT_CODE%^)
    goto :maybe_pause
)

exit /b 0

:maybe_pause
if not defined COMFYVIEW_NO_PAUSE goto :check_ci
if /i "%COMFYVIEW_NO_PAUSE: =%"=="1" goto :done
:check_ci
if defined CI goto :done
pause
:done
exit /b %EXIT_CODE%
