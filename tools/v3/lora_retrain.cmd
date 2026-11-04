@echo off
rem Retrain the production generator's LoRA_ts (tag screening) and LoRA_keep (_Keep + kept v3 pictures) from the
rem folders as they are now. The library export is brought up to date first. On the CPU while ComfyUI runs (a few
rem hours); stopped, it goes on from the adapter it was on when run again. The output also goes to DATA\lora_retrain.log.
cd /d "%~dp0.."
"E:\GEMINI workspace\eg2-venv\Scripts\python.exe" -X utf8 -u -W ignore -m v3.lora_retrain train --export %* 2>&1 | powershell -NoProfile -Command "$input | Tee-Object -Append -FilePath \"$env:APPDATA\com.kill9.comfyview\preference-lab\v3\lora_retrain.log\""
pause
