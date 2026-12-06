# Registers a scheduled task that starts the v3 supervisor at logon, so work stopped by a shutdown goes on by
# itself. Run once, by the user (it changes Windows' scheduled tasks):
#     powershell -ExecutionPolicy Bypass -File "tools\v3\install_task.ps1"
# Remove with:  Unregister-ScheduledTask -TaskName "ComfyView v3 workers" -Confirm:$false
$py = (Get-Command python).Source
$script = Join-Path $PSScriptRoot "supervise.py"
$action = New-ScheduledTaskAction -Execute $py -Argument "-X utf8 `"$script`"" -WorkingDirectory (Split-Path $PSScriptRoot)
$trigger = New-ScheduledTaskTrigger -AtLogOn -User $env:USERNAME
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit (New-TimeSpan -Days 30)
Register-ScheduledTask -TaskName "ComfyView v3 workers" -Action $action -Trigger $trigger -Settings $settings -Description "Resumes v3 render and tag jobs after a restart" -Force
