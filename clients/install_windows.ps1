$ErrorActionPreference = "Stop"

$HubUrl = "__HUB_URL__"
$Token  = "__TOKEN__"
$AppDir = Join-Path $env:LOCALAPPDATA "TailClip"
$CfgDir = Join-Path $env:APPDATA "TailClip"
$StartupDir = [Environment]::GetFolderPath("Startup")

New-Item -ItemType Directory -Force -Path $AppDir, $CfgDir, (Join-Path $env:USERPROFILE "Downloads\TailClip") | Out-Null

@{ url = $HubUrl; token = $Token } | ConvertTo-Json | Set-Content -Encoding UTF8 (Join-Path $CfgDir "config.json")

$Headers = @{ "X-TailClip-Token" = $Token }
$AgentScript = Join-Path $AppDir "windows_agent.ps1"
Invoke-RestMethod -Uri "$HubUrl/install/windows_agent.ps1" -Headers $Headers -OutFile $AgentScript

# Silent launcher VBS so no PowerShell window flashes on login. Unicode: the path has the
# user's name in it, and ASCII would turn an accent into a question mark.
$VbsPath = Join-Path $AppDir "launch-hidden.vbs"
@"
Set sh = CreateObject("WScript.Shell")
sh.Run "powershell.exe -NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -STA -File ""$AgentScript""", 0, False
"@ | Set-Content -Encoding Unicode $VbsPath

# Startup shortcut
$WshShell = New-Object -ComObject WScript.Shell
$Shortcut = $WshShell.CreateShortcut((Join-Path $StartupDir "TailClip.lnk"))
$Shortcut.TargetPath = "wscript.exe"
$Shortcut.Arguments = "`"$VbsPath`""
$Shortcut.WorkingDirectory = $AppDir
$Shortcut.Save()

# Stop any previous instance and start now
Get-CimInstance Win32_Process | Where-Object { $_.CommandLine -like "*windows_agent.ps1*" } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
Start-Process "wscript.exe" -ArgumentList "`"$VbsPath`""

Write-Host "TailClip is running in the background. It starts at login and updates itself from the hub." -ForegroundColor Green
Write-Host "  Hub:       $HubUrl"
Write-Host "  Downloads: $env:USERPROFILE\Downloads\TailClip"
Write-Host "  Log:       $AppDir\agent.log"
