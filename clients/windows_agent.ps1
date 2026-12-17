# TailClip Windows Automatic Clipboard & Explorer File Sync Agent
# Pure PowerShell + .NET (Windows 10/11 built-in) — zero external dependencies.
# Syncs Text, Images, and real Explorer Files (GetFileDropList / SetFileDropList) over Tailscale.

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

$cfg = Get-Content -Raw $ConfigPath | ConvertFrom-Json
$HubUrl = $cfg.url.TrimEnd('/')
$Token = $cfg.token.Trim()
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
        $dest = Join-Path $DownloadsDir $fname
        $bytes = $Http.GetByteArrayAsync("$HubUrl/api/files/$id").GetAwaiter().GetResult()
        [System.IO.File]::WriteAllBytes($dest, $bytes)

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
        Push-ClipBinary $bytes "screenshot.png" "image/png" "image"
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
    param($HubUrl, $Token, $Device, $Platform, $Queue, $LogPath)
    Add-Type -AssemblyName System.Net.Http
    $backoff = 1
    while ($true) {
        $client = [System.Net.Http.HttpClient]::new()
        $client.Timeout = [TimeSpan]::FromMilliseconds([System.Threading.Timeout]::Infinite)
        $client.DefaultRequestHeaders.Add("X-TailClip-Token", $Token)
        try {
            $url = "$HubUrl/api/events?device=$([Uri]::EscapeDataString($Device))&platform=$Platform"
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
                elseif ($line.StartsWith("data:") -and $ev -eq "clip") {
                    $Queue.Enqueue($line.Substring(5).Trim())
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
$null = $ps.AddScript($SseScript).AddArgument($HubUrl).AddArgument($Token).AddArgument($Device).AddArgument($Platform).AddArgument($IncomingQueue).AddArgument($LogPath)
$null = $ps.BeginInvoke()
Write-Log "Agent started: $Device -> $HubUrl"

while ($true) {
    # 1. Drain any incoming remote clips first
    $jsonMsg = $null
    while ($IncomingQueue.TryDequeue([ref]$jsonMsg)) {
        try { Apply-RemoteItem ($jsonMsg | ConvertFrom-Json) }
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
