# TailClip Windows agent: syncs text, images and Explorer files with the hub.
# PowerShell and .NET as shipped with Windows 10 and 11, with no other dependencies.
# Updates itself: when the hub serves a different copy of this file, the agent downloads
# it, checks it, replaces itself and restarts. Set "auto_update": false in
# %APPDATA%\TailClip\config.json to turn that off.

Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
Add-Type -AssemblyName System.Net.Http
# Windows bumps this counter on every clipboard change, so the poll loop only reads
# (and hashes/encodes) clipboard content when something actually changed.
Add-Type -Namespace TailClip -Name Native -MemberDefinition @'
[DllImport("user32.dll")] public static extern uint GetClipboardSequenceNumber();
'@

$ConfigPath = Join-Path $env:APPDATA "TailClip\config.json"
$DownloadsDir = Join-Path $env:USERPROFILE "Downloads\TailClip"
$AppDir = Join-Path $env:LOCALAPPDATA "TailClip"
$LogPath = Join-Path $AppDir "agent.log"
New-Item -ItemType Directory -Force -Path $DownloadsDir, $AppDir | Out-Null

function Write-Log([string]$Msg) {
    try {
        if ((Test-Path $LogPath) -and (Get-Item $LogPath).Length -gt 1MB) { Move-Item -Force $LogPath "$LogPath.1" }
        Add-Content -Path $LogPath -Value ("{0:yyyy-MM-dd HH:mm:ss} {1}" -f (Get-Date), $Msg)
    } catch {}
}

$AgentVersion = "0.29.2"
$AgentFile = $PSCommandPath

# One agent at a time. A restarted or updated agent waits for the old one to exit.
$script:Mutex = [System.Threading.Mutex]::new($false, "Local\TailClipAgent")
try { $owned = $script:Mutex.WaitOne(20000) } catch [System.Threading.AbandonedMutexException] { $owned = $true }
if (-not $owned) { Write-Log "Another TailClip agent is running; exiting"; exit }

$cfg = Get-Content -Raw $ConfigPath | ConvertFrom-Json
$HubUrl = $cfg.url.TrimEnd('/')
$Token = $cfg.token.Trim()
$AutoUpdate = $cfg.auto_update -ne $false
$Device = $env:COMPUTERNAME
$Platform = "windows"
$MaxAutoBytes = 150MB

function Get-ClipboardSeq { return [TailClip.Native]::GetClipboardSequenceNumber() }

$script:LastSha = ""
# Start from the current clipboard state: whatever was copied before the agent started
# (login, restart) is not pushed, so it can't overwrite newer clips on other devices.
$script:LastSeq = Get-ClipboardSeq
$script:RetryAt = [DateTime]::MinValue

function Get-Sha256Hex([byte[]]$Bytes) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        return ([System.BitConverter]::ToString($sha.ComputeHash($Bytes)) -replace '-', '').ToLowerInvariant()
    } finally { $sha.Dispose() }
}

$Http = [System.Net.Http.HttpClient]::new()
$Http.Timeout = [TimeSpan]::FromSeconds(120)
$Http.DefaultRequestHeaders.Add("X-TailClip-Token", $Token)
$Http.DefaultRequestHeaders.Add("X-TailClip-Device", $Device)
$Http.DefaultRequestHeaders.Add("X-TailClip-Platform", $Platform)

function Assert-Success($Response) {
    try { $null = $Response.EnsureSuccessStatusCode() } finally { $Response.Dispose() }
}

function Push-ClipText([string]$Text) {
    $payload = (@{ text = $Text; device = $Device; platform = $Platform } | ConvertTo-Json -Compress)
    $content = [System.Net.Http.StringContent]::new($payload, [System.Text.Encoding]::UTF8, "application/json")
    Assert-Success ($Http.PostAsync("$HubUrl/api/clip", $content).GetAwaiter().GetResult())
}

function Push-ClipBinary([byte[]]$Bytes, [string]$FileName, [string]$Mime, [string]$Kind) {
    $req = [System.Net.Http.HttpRequestMessage]::new([System.Net.Http.HttpMethod]::Post, "$HubUrl/api/clip")
    $req.Content = [System.Net.Http.ByteArrayContent]::new($Bytes)
    $req.Content.Headers.ContentType = [System.Net.Http.Headers.MediaTypeHeaderValue]::Parse($Mime)
    $req.Headers.Add("X-TailClip-Filename", [Uri]::EscapeDataString($FileName))
    $req.Headers.Add("X-TailClip-Kind", $Kind)
    Assert-Success ($Http.SendAsync($req).GetAwaiter().GetResult())
}

# Puts a received file in Downloads\TailClip, whole or not at all, and never over another one of
# the same name: "a.pdf", then "a (2).pdf". The same file received again is reused.
function Save-Received([string]$FileName, [byte[]]$Bytes) {
    $FileName = [System.IO.Path]::GetFileName($FileName)
    if ($FileName -in "", ".", "..") { $FileName = "clip" }
    $stem = [System.IO.Path]::GetFileNameWithoutExtension($FileName)
    $ext = [System.IO.Path]::GetExtension($FileName)
    $null = New-Item -ItemType Directory -Force -Path $DownloadsDir
    # Left by a save that was cut off.
    Get-ChildItem -LiteralPath $DownloadsDir -File -Force -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match '^\.[0-9a-f]{32}\.part$' -and $_.LastWriteTime -lt (Get-Date).AddHours(-1) } |
        Remove-Item -Force -ErrorAction SilentlyContinue
    $part = Join-Path $DownloadsDir (".{0}.part" -f [Guid]::NewGuid().ToString("N"))
    try {
        [System.IO.File]::WriteAllBytes($part, $Bytes)
        for ($n = 1; ; $n++) {
            $name = if ($n -eq 1) { $FileName } else { "$stem ($n)$ext" }
            $dest = Join-Path $DownloadsDir $name
            # This fails if there is something of that name.
            try { [System.IO.File]::Move($part, $dest); return $dest }
            catch { if (-not (Test-Path -LiteralPath $dest)) { throw } }
            try {
                if ((Test-Path -LiteralPath $dest -PathType Leaf) -and (Get-Item -LiteralPath $dest -Force).Length -eq $Bytes.Length -and
                    (Get-Sha256Hex ([System.IO.File]::ReadAllBytes($dest))) -eq (Get-Sha256Hex $Bytes)) { return $dest }
            } catch { } # Whatever can't be read is another file.
        }
    } finally { Remove-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue }
}

function Get-ScreenshotName { return (Get-Date -Format "'Screenshot 'yyyy-MM-dd' at 'HH.mm.ss'.png'") }

# Password managers mark what they copy so clipboard tools skip it (Windows clipboard
# history and cloud sync honour the same formats).
function Test-PrivateClipboard {
    $d = [System.Windows.Forms.Clipboard]::GetDataObject()
    if (-not $d) { return $false }
    foreach ($fmt in "ExcludeClipboardContentFromMonitorProcessing", "Clipboard Viewer Ignore") {
        if ($d.GetDataPresent($fmt)) { return $true }
    }
    foreach ($fmt in "CanIncludeInClipboardHistory", "CanUploadToCloudClipboard") {
        if ($d.GetDataPresent($fmt)) {
            $v = $d.GetData($fmt)
            if ($v -is [System.IO.MemoryStream]) {
                $b = $v.ToArray()
                if ($b.Length -ge 4 -and [BitConverter]::ToInt32($b, 0) -eq 0) { return $true }
            }
        }
    }
    return $false
}

# Replaces this script with the hub's copy when the hashes differ, then restarts.
function Update-Self([string]$Want) {
    if (-not $AutoUpdate -or -not $Want -or -not $AgentFile) { return }
    if ((Get-Sha256Hex ([System.IO.File]::ReadAllBytes($AgentFile))) -eq $Want) { return }
    $bytes = $Http.GetByteArrayAsync("$HubUrl/install/windows_agent.ps1").GetAwaiter().GetResult()
    if ((Get-Sha256Hex $bytes) -ne $Want) { Write-Log "update skipped: the download didn't match the hub's hash"; return }
    $text = [System.Text.Encoding]::UTF8.GetString($bytes).TrimStart([char]0xFEFF)
    $errors = $null
    $null = [System.Management.Automation.Language.Parser]::ParseInput($text, [ref]$null, [ref]$errors)
    if ($errors) { Write-Log "update skipped: the new agent doesn't parse"; return }
    [System.IO.File]::WriteAllBytes("$AgentFile.new", $bytes)
    Copy-Item -Force -LiteralPath $AgentFile -Destination "$AgentFile.bak"
    Move-Item -Force -LiteralPath "$AgentFile.new" -Destination $AgentFile
    Write-Log "Updated from the hub; restarting"
    $vbs = Join-Path $AppDir "launch-hidden.vbs"
    if (Test-Path $vbs) {
        Start-Process "wscript.exe" -ArgumentList "`"$vbs`""
    } else {
        Start-Process "powershell.exe" -WindowStyle Hidden -ArgumentList "-NoProfile -ExecutionPolicy Bypass -STA -File `"$AgentFile`""
    }
    $script:Mutex.ReleaseMutex()
    [Environment]::Exit(0)
}

function Apply-RemoteItem($Item) {
    if (-not $Item -or $Item.device -eq $Device) { return }
    if ($Item.sha256 -and $Item.sha256 -eq $script:LastSha) { return }
    $script:LastSha = $Item.sha256

    if ($Item.kind -eq "text") {
        if ($Item.text) {
            [System.Windows.Forms.Clipboard]::SetText([string]$Item.text)
        }
    } else {
        $id = [Uri]::EscapeDataString([string]$Item.id)
        $fname = if ($Item.filename) { [string]$Item.filename } else { "clip-$id.bin" }
        $bytes = $Http.GetByteArrayAsync("$HubUrl/api/files/$id").GetAwaiter().GetResult()
        $dest = Save-Received $fname $bytes

        $setAsImage = $false
        if ($Item.kind -eq "image" -and ($Item.mime -like "image/*")) {
            $ms = [System.IO.MemoryStream]::new($bytes)
            try {
                $img = [System.Drawing.Image]::FromStream($ms)
                [System.Windows.Forms.Clipboard]::SetImage($img)
                $setAsImage = $true
            } catch {
                Write-Log "image decode failed for $fname, sending as file: $($_.Exception.Message)"
            } finally { $ms.Dispose() }
        }
        if (-not $setAsImage) {
            $sc = [System.Collections.Specialized.StringCollection]::new()
            $null = $sc.Add($dest)
            [System.Windows.Forms.Clipboard]::SetFileDropList($sc)
        }
    }
    # Our own write must not be read back as a local change: re-encoding a received
    # image yields different bytes (and a new hash), which used to echo it to the hub.
    $script:LastSeq = Get-ClipboardSeq
}

function Sync-LocalClipboard {
    if (Test-PrivateClipboard) { return }
    if ([System.Windows.Forms.Clipboard]::ContainsFileDropList()) {
        $count = 0
        foreach ($f in [System.Windows.Forms.Clipboard]::GetFileDropList()) {
            if ($count -ge 5) { break }
            if (-not (Test-Path -LiteralPath $f -PathType Leaf)) { continue }
            $fi = Get-Item -LiteralPath $f
            if ($fi.Length -le 0 -or $fi.Length -gt $MaxAutoBytes) { continue }
            $count++
            $bytes = [System.IO.File]::ReadAllBytes($f)
            $sha = Get-Sha256Hex $bytes
            if ($sha -eq $script:LastSha) { continue }
            $ext = $fi.Extension.ToLowerInvariant()
            $isImg = @(".png",".jpg",".jpeg",".webp",".gif") -contains $ext
            $mime = if ($ext -eq ".png") { "image/png" } elseif ($ext -in @(".jpg",".jpeg")) { "image/jpeg" } else { "application/octet-stream" }
            Push-ClipBinary $bytes $fi.Name $mime ($(if ($isImg) { "image" } else { "file" }))
            $script:LastSha = $sha
        }
    } elseif ([System.Windows.Forms.Clipboard]::ContainsImage()) {
        $img = [System.Windows.Forms.Clipboard]::GetImage()
        if (-not $img) { return }
        $ms = [System.IO.MemoryStream]::new()
        try {
            $img.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
            $bytes = $ms.ToArray()
        } finally { $ms.Dispose(); $img.Dispose() }
        if ($bytes.Length -le 0 -or $bytes.Length -gt $MaxAutoBytes) { return }
        $sha = Get-Sha256Hex $bytes
        if ($sha -eq $script:LastSha) { return }
        Push-ClipBinary $bytes (Get-ScreenshotName) "image/png" "image"
        $script:LastSha = $sha
    } elseif ([System.Windows.Forms.Clipboard]::ContainsText()) {
        $txt = [System.Windows.Forms.Clipboard]::GetText()
        if (-not $txt) { return }
        $sha = Get-Sha256Hex ([System.Text.Encoding]::UTF8.GetBytes($txt))
        if ($sha -eq $script:LastSha) { return }
        Push-ClipText $txt
        $script:LastSha = $sha
    }
}

# Background runspace streams real-time SSE events into a concurrent queue;
# STA main thread handles both Windows Clipboard reads and writes cleanly.
$IncomingQueue = [System.Collections.Concurrent.ConcurrentQueue[string]]::new()
$SseScript = {
    param($HubUrl, $Token, $Device, $Platform, $Queue, $LogPath, $AgentVersion)
    Add-Type -AssemblyName System.Net.Http
    $backoff = 1
    while ($true) {
        $client = [System.Net.Http.HttpClient]::new()
        $client.Timeout = [TimeSpan]::FromMilliseconds([System.Threading.Timeout]::Infinite)
        $client.DefaultRequestHeaders.Add("X-TailClip-Token", $Token)
        try {
            $url = "$HubUrl/api/events?device=$([Uri]::EscapeDataString($Device))&platform=$Platform&version=$AgentVersion"
            $resp = $client.GetAsync($url, [System.Net.Http.HttpCompletionOption]::ResponseHeadersRead).GetAwaiter().GetResult()
            $null = $resp.EnsureSuccessStatusCode()
            $stream = $resp.Content.ReadAsStreamAsync().GetAwaiter().GetResult()
            $reader = [System.IO.StreamReader]::new($stream)
            $backoff = 1
            $ev = ""
            while (-not $reader.EndOfStream) {
                $line = $reader.ReadLine()
                if ([string]::IsNullOrEmpty($line)) { $ev = ""; continue }
                if ($line.StartsWith(":")) { continue }
                if ($line.StartsWith("event:")) { $ev = $line.Substring(6).Trim() }
                elseif ($line.StartsWith("data:") -and ($ev -eq "clip" -or $ev -eq "hello")) {
                    $Queue.Enqueue("$ev`n" + $line.Substring(5).Trim())
                }
            }
            # Hub closed the stream cleanly (e.g. restart): pause before reconnecting.
            Start-Sleep -Seconds 1
        } catch {
            try { Add-Content -Path $LogPath -Value ("{0:yyyy-MM-dd HH:mm:ss} SSE error, retry in {1}s: {2}" -f (Get-Date), $backoff, $_.Exception.Message) } catch {}
            Start-Sleep -Seconds $backoff
            $backoff = [Math]::Min($backoff * 2, 15)
        } finally {
            $client.Dispose()
        }
    }
}

$ps = [PowerShell]::Create()
$null = $ps.AddScript($SseScript).AddArgument($HubUrl).AddArgument($Token).AddArgument($Device).AddArgument($Platform).AddArgument($IncomingQueue).AddArgument($LogPath).AddArgument($AgentVersion)
$null = $ps.BeginInvoke()
Write-Log "Agent $AgentVersion started: $Device -> $HubUrl"

while ($true) {
    # 1. Drain any incoming remote clips first
    $msg = $null
    while ($IncomingQueue.TryDequeue([ref]$msg)) {
        $ev, $json = $msg -split "`n", 2
        if ($ev -eq "hello") {
            try { Update-Self ([string](($json | ConvertFrom-Json).agents.windows)) }
            catch { Write-Log "update failed: $($_.Exception.Message)" }
            continue
        }
        try { Apply-RemoteItem ($json | ConvertFrom-Json) }
        catch { Write-Log "apply remote failed: $($_.Exception.Message)" }
    }

    # 2. Read the local clipboard only when Windows reports a change
    $seq = Get-ClipboardSeq
    if ($seq -ne $script:LastSeq -and (Get-Date) -ge $script:RetryAt) {
        try {
            Sync-LocalClipboard
            $script:LastSeq = $seq
        } catch {
            # Leave LastSeq unchanged so the same change is retried (e.g. hub offline).
            Write-Log "local sync failed, retrying in 5s: $($_.Exception.Message)"
            $script:RetryAt = (Get-Date).AddSeconds(5)
        }
    }

    Start-Sleep -Milliseconds 300
}
