# Clicks "Update and restart" in the real Windows app and waits for the new version to run. Then
# once more with "Install updates automatically" switched on and nobody clicking.
#
#   scripts/update-check.ps1 <installer> <TailClip.exe that calls itself 0.0.1> [folder for screenshots]
#
# The installer is any version's: it puts TailClip where people have it. The old app then takes
# the place of the installed one, finds the latest release on GitHub, and is told to install it
# through Windows' accessibility interface, as a screen reader would.
# It installs and removes TailClip for this user, so it only runs in CI.
param([Parameter(Mandatory)][string]$Setup, [Parameter(Mandatory)][string]$Old, [string]$Shots)
$ErrorActionPreference = 'Stop'
if (-not $env:CI) { throw 'update-check: this replaces the TailClip that is installed, so it only runs in CI.' }
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Windows.Forms, System.Drawing
$folder = "$env:LOCALAPPDATA\Programs\TailClip"
$app = "$folder\TailClip.exe"

function Shot($name) {
    if (-not $Shots) { return }
    New-Item -ItemType Directory -Force $Shots | Out-Null
    $b = [Windows.Forms.Screen]::PrimaryScreen.Bounds
    $image = New-Object Drawing.Bitmap $b.Width, $b.Height
    [Drawing.Graphics]::FromImage($image).CopyFromScreen($b.Location, [Drawing.Point]::Empty, $b.Size)
    $image.Save((Join-Path (Resolve-Path $Shots) "$name.png"))
}
function Until($what, $seconds, $done) {
    $end = (Get-Date).AddSeconds($seconds)
    while ((Get-Date) -lt $end) {
        $r = & $done
        if ($r) { return $r }
        Start-Sleep -Milliseconds 300
    }
    Shot 'update-failed'
    Write-Output "::error::update-check: never happened: $what" | Out-Host
    exit 1
}
function Run($exe, $seconds, [string[]]$with) {
    # Not Start-Process -Wait: it also waits for the app that the installer opens.
    $p = Start-Process $exe $with -PassThru
    if (-not $p.WaitForExit($seconds * 1000)) { throw "$exe is still running after $seconds s" }
    if ($p.ExitCode) { throw "$exe ended with $($p.ExitCode)" }
}
function Find($in, $name) {
    $like = New-Object Windows.Automation.PropertyCondition ([Windows.Automation.AutomationElement]::NameProperty), $name
    $in.FindFirst([Windows.Automation.TreeScope]::Descendants, $like)
}

Run $Setup 120 '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART'
Stop-Process -Name TailClip -Force -ErrorAction SilentlyContinue
Until 'the installed app has closed' 10 { -not (Get-Process TailClip -ErrorAction SilentlyContinue) } | Out-Null
Copy-Item $Old $app -Force
if ((Get-Item $app).VersionInfo.ProductVersion -ne '0.0.1') { throw 'the old app does not call itself 0.0.1' }

# In a made-up group, or it would show its welcome window. Starting it again opens Settings.
$first = Start-Process $app '--join', "tailclip://join?k=$('A' * 43)" -PassThru
Start-Sleep 3
Run $app 20 '--show'
$top = [Windows.Automation.AutomationElement]::RootElement
$window = Until 'Settings opens' 20 { Find $top 'TailClip Settings' }
$button = Until 'the app finds the update' 60 {
    $b = Find $window 'Update and restart'
    if (-not $b) { # Also on the tab that says About.
        $tab = Find $window 'About'
        if ($tab) { $s = $null; if ($tab.TryGetCurrentPattern([Windows.Automation.SelectionItemPattern]::Pattern, [ref]$s)) { $s.Select() } }
    }
    $b
}
Shot 'update-found'
$clicked = Get-Date
$button.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()

function Replaced($old, $since, $seconds, $how) {
    Until "the old app closes, $how" $seconds { $old.HasExited } | Out-Null
    $new = Until 'the new app starts' 60 { Get-Process TailClip -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $app -and $_.Id -ne $old.Id } }
    $version = (Get-Item $app).VersionInfo.ProductVersion
    Start-Sleep 5
    Shot "updated-$how"
    if ($version -notmatch '^\d+\.\d+\.\d+$' -or $version -eq '0.0.1') { Write-Output "::error::update-check: the installed app is version $version" | Out-Host; exit 1 }
    if (@($new).Count -ne 1 -or $new.HasExited) { Write-Output "::error::update-check: the new app does not stay open" | Out-Host; exit 1 }
    Write-Output "update-check: 0.0.1 became $version in $([int]($new.StartTime - $since).TotalSeconds) s, $how" | Out-Host
    Stop-Process -Name TailClip -Force
    Until 'the new app has closed' 10 { -not (Get-Process TailClip -ErrorAction SilentlyContinue) } | Out-Null
}
Replaced $first $clicked 180 'clicked'

# It keeps the group it was in, and opens no window. Nobody has touched this computer's mouse for
# longer than the five minutes the app waits, unless it has only just started.
Copy-Item $Old $app -Force
$settings = "$env:APPDATA\TailClip\app.json"
$s = Get-Content $settings -Raw -ErrorAction SilentlyContinue | ConvertFrom-Json -AsHashtable
if (-not $s) { $s = @{ sync_files = $true } }
$s['auto_update'] = $true
$s | ConvertTo-Json | Set-Content $settings
$second = Start-Process $app '--background' -PassThru
Replaced $second (Get-Date) 480 'by itself'

Run "$folder\unins000.exe" 120 '/VERYSILENT', '/SUPPRESSMSGBOXES'
