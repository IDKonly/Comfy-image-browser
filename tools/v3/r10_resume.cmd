@echo off
rem r10 after the PC was off: the supervisor and the planner start again in the background (no windows); each
rem leaves at once if one is already running. Start ComfyUI as usual (run_nvidia_gpu.bat) for pictures to be drawn.
cd /d "%~dp0.."
"E:\GEMINI workspace\eg2-venv\Scripts\python.exe" -X utf8 -m v3.r10_round resume
pause
