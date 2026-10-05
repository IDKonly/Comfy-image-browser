@echo off
rem Opens the preference lab in the browser. Close this window to stop it.
rem The first run builds it, which takes a few minutes; later runs start in seconds.
rem
rem Built with cargo but started directly, not with `cargo run`: cargo keeps what it runs in a
rem job that takes every child down with it, and an automatic round started from the lab should
rem keep rendering after this window is closed.
cd /d "%~dp0..\src-tauri"
cargo build --release --bin preference-lab
if errorlevel 1 (
  pause
  exit /b 1
)
target\release\preference-lab.exe
if errorlevel 1 pause
