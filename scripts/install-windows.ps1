<#
.SYNOPSIS
  Zero-friction installer & updater for moviebox-stremio-addon on Windows (x64).
  Binds to 0.0.0.0:7000, starts a free Cloudflare Quick Tunnel (HTTPS), and installs
  the `addon` command into your User PATH so you can run `addon` anytime in PowerShell/CMD.
.EXAMPLE
  irm https://raw.githubusercontent.com/Boss17536/moviebox-stremio-addon/main/scripts/install-windows.ps1 | iex
#>
$ErrorActionPreference = 'Stop'

$Repo            = if ($env:ADDON_REPO) { $env:ADDON_REPO } else { 'Boss17536/moviebox-stremio-addon' }
$InstallDir      = if ($env:ADDON_DIR)  { $env:ADDON_DIR }  else { Join-Path $env:LOCALAPPDATA 'moviebox-stremio-addon' }
$BindAddr        = if ($env:LOCAL_ONLY -eq '1') { '127.0.0.1' } else { '0.0.0.0' }
$EnableTunnel    = ($env:DISABLE_TUNNEL -ne '1')
$AssetName       = 'moviebox-stremio-addon-windows-x86_64.exe'
$BinPath         = Join-Path $InstallDir 'moviebox-stremio-addon.exe'
$CloudflaredPath = Join-Path $InstallDir 'cloudflared.exe'
$EnvPath         = Join-Path $InstallDir '.env'
$NoTunnelFlag    = Join-Path $InstallDir '.no-tunnel'
$AddonPs1Path    = Join-Path $InstallDir 'addon.ps1'
$BinShimDir      = Join-Path $InstallDir 'bin'
$AddonCmdPath    = Join-Path $BinShimDir 'addon.cmd'
$LauncherPath    = Join-Path $InstallDir 'start-addon.ps1'
$StartupDir      = [Environment]::GetFolderPath('Startup')
$StartupShortcut = Join-Path $StartupDir 'MovieBox Stremio Addon.lnk'
$EnableStartup   = ($env:NO_STARTUP -ne '1')

function New-RandomHex64 {
    $bytes = New-Object byte[] 32
    $rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
    try {
        $rng.GetBytes($bytes)
    } finally {
        $rng.Dispose()
    }
    return ([System.BitConverter]::ToString($bytes) -replace '-', '').ToLowerInvariant()
}

function Invoke-FileDownload {
    param(
        [Parameter(Mandatory = $true)][string]$Url,
        [Parameter(Mandatory = $true)][string]$Destination
    )
    if (Get-Command curl.exe -ErrorAction SilentlyContinue) {
        & curl.exe -fSL --retry 3 --retry-delay 2 -o $Destination $Url
        if ($LASTEXITCODE -ne 0) {
            throw "Download failed (curl exit $LASTEXITCODE) for $Url"
        }
    } else {
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
        Invoke-WebRequest -Uri $Url -OutFile $Destination -UseBasicParsing
    }
}

New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
New-Item -ItemType Directory -Force -Path (Join-Path $InstallDir 'data') | Out-Null
New-Item -ItemType Directory -Force -Path $BinShimDir | Out-Null

# Stop any running addon instance so the binary can be replaced cleanly
$running = Get-Process -Name 'moviebox-stremio-addon' -ErrorAction SilentlyContinue
if ($running) {
    Write-Host '[*] Stopping running moviebox-stremio-addon process...' -ForegroundColor Yellow
    $running | Stop-Process -Force
    Start-Sleep -Milliseconds 500
}

# Stop only our managed cloudflared instance when explicitly asked to disable/reset it.
# By default, keep an existing tunnel alive across updates so its propagated trycloudflare.com URL stays intact!
if (-not $EnableTunnel -or $env:NEW_TUNNEL -eq '1') {
    try {
        $managedTunnels = Get-CimInstance Win32_Process -Filter "Name='cloudflared.exe'" -ErrorAction SilentlyContinue |
            Where-Object { $_.ExecutablePath -eq $CloudflaredPath -or $_.CommandLine -like '*127.0.0.1:7000*' }
        foreach ($t in $managedTunnels) {
            Stop-Process -Id $t.ProcessId -Force -ErrorAction SilentlyContinue
        }
    } catch {}
}

$DownloadUrl = "https://github.com/$Repo/releases/latest/download/$AssetName"
$SumsUrl     = "https://github.com/$Repo/releases/latest/download/SHA256SUMS.txt"
$SumsPath    = Join-Path $InstallDir 'SHA256SUMS.txt'
Write-Host "[*] Downloading latest Windows release from $DownloadUrl ..." -ForegroundColor Cyan
try {
    Invoke-FileDownload -Url $DownloadUrl -Destination $BinPath
    Invoke-FileDownload -Url $SumsUrl -Destination $SumsPath
} catch {
    Write-Host "[!] $($_.Exception.Message). Make sure a GitHub Release exists at https://github.com/$Repo/releases" -ForegroundColor Red
    exit 1
}

# Verify SHA-256 checksum against the release SHA256SUMS.txt before executing
$expectedLine = Get-Content -Path $SumsPath | Where-Object { $_ -match "\s+\*?$([regex]::Escape($AssetName))$" } | Select-Object -First 1
if (-not $expectedLine) {
    Remove-Item $BinPath, $SumsPath -Force -ErrorAction SilentlyContinue
    Write-Host "[!] SHA-256 verification failed: $AssetName not found in SHA256SUMS.txt. Aborting." -ForegroundColor Red
    exit 1
}
$expectedHash = ($expectedLine -split '\s+')[0].Trim().ToLowerInvariant()
$actualHash   = (Get-FileHash -Path $BinPath -Algorithm SHA256).Hash.ToLowerInvariant()
Remove-Item $SumsPath -Force -ErrorAction SilentlyContinue
if ($actualHash -ne $expectedHash) {
    Remove-Item $BinPath -Force -ErrorAction SilentlyContinue
    Write-Host "[!] SHA-256 mismatch! Expected $expectedHash, got $actualHash. Deleted binary and aborted." -ForegroundColor Red
    exit 1
}
Write-Host "[OK] SHA-256 verified: $actualHash" -ForegroundColor Green

# Create .env on first install; preserve existing SECRET_KEY on updates and enable LAN binding
if (Test-Path $EnvPath) {
    Write-Host "[*] Keeping existing .env at $EnvPath" -ForegroundColor Green
    $rawEnv = Get-Content -Path $EnvPath -Raw
    if ($BindAddr -eq '0.0.0.0' -and $rawEnv -match '(?m)^BIND_ADDR=127\.0\.0\.1\s*$') {
        $rawEnv = $rawEnv -replace '(?m)^BIND_ADDR=127\.0\.0\.1\s*$', 'BIND_ADDR=0.0.0.0'
        Set-Content -Path $EnvPath -Value $rawEnv -Encoding UTF8
        Write-Host '[*] Updated BIND_ADDR to 0.0.0.0 for Home Wi-Fi / LAN access' -ForegroundColor Cyan
    }
} else {
    $SecretKey = New-RandomHex64
    $envContent = @"
SECRET_KEY=$SecretKey
BIND_ADDR=$BindAddr
PORT=7000
DIRECT_LINK_MODE=false
ULTRA_FAST_MODE=false
SQLITE_PATH=./data/moviebox_addon.db
RUST_LOG=info
"@
    Set-Content -Path $EnvPath -Value $envContent -Encoding UTF8
    Write-Host "[*] Created .env with a new 64-char SECRET_KEY at $EnvPath" -ForegroundColor Green
}

# Persist tunnel preference for the `addon` command
if ($EnableTunnel) {
    Remove-Item $NoTunnelFlag -Force -ErrorAction SilentlyContinue
    $CfUrl = 'https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-windows-amd64.exe'
    if (-not (Test-Path $CloudflaredPath) -or $env:UPDATE_TUNNEL -eq '1') {
        Write-Host '[*] Downloading Cloudflare Tunnel (cloudflared) for universal HTTPS access...' -ForegroundColor Cyan
        try {
            Invoke-FileDownload -Url $CfUrl -Destination $CloudflaredPath
        } catch {
            Write-Host "[!] Could not download cloudflared ($($_.Exception.Message)). Continuing with local/LAN URLs only." -ForegroundColor Yellow
        }
    }
} else {
    Set-Content -Path $NoTunnelFlag -Value 'disabled' -Encoding ASCII
}

# Allow inbound TCP 7000 on Private (Home) networks if running elevated
$fwConfigured = $false
if ($BindAddr -eq '0.0.0.0') {
    $isAdmin = ([Security.Principal.WindowsPrincipal] [Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    if ($isAdmin) {
        if (-not (Get-NetFirewallRule -DisplayName 'MovieBox Stremio Addon' -ErrorAction SilentlyContinue)) {
            New-NetFirewallRule -DisplayName 'MovieBox Stremio Addon' -Direction Inbound -Protocol TCP -LocalPort 7000 -Profile Private -Action Allow | Out-Null
            Write-Host '[*] Added Windows Firewall rule for TCP port 7000 (Private/Home network)' -ForegroundColor Green
        }
        $fwConfigured = $true
    }
}

# Write the reusable `addon` helper script (works from PowerShell, CMD, or Windows Terminal)
$addonPs1Content = @'
param(
    [Parameter(Position = 0)]
    [ValidateSet('start', 'stop', 'restart', 'status', 'url', 'logs', 'fast')]
    [string]$Action = 'start',
    [switch]$Quiet
)
$ErrorActionPreference = 'SilentlyContinue'

$InstallDir      = Split-Path -Parent $MyInvocation.MyCommand.Path
$BinPath         = Join-Path $InstallDir 'moviebox-stremio-addon.exe'
$CloudflaredPath = Join-Path $InstallDir 'cloudflared.exe'
$EnvPath         = Join-Path $InstallDir '.env'
$NoTunnelFlag    = Join-Path $InstallDir '.no-tunnel'
$LogPath         = Join-Path $InstallDir 'addon.log'
$ErrLogPath      = Join-Path $InstallDir 'addon.err.log'
$TunnelLogPath   = Join-Path $InstallDir 'tunnel.log'
$TunnelErrPath   = Join-Path $InstallDir 'tunnel.err.log'
$UrlFilePath     = Join-Path $InstallDir 'current-url.txt'

function Read-DotEnv {
    $map = @{}
    if (-not (Test-Path $EnvPath)) { return $map }
    $lines = Get-Content -Path $EnvPath -Encoding UTF8
    foreach ($raw in $lines) {
        $line = $raw.TrimStart([char]0xFEFF).Trim()
        if (-not $line -or $line.StartsWith('#')) { continue }
        $idx = $line.IndexOf('=')
        if ($idx -lt 1) { continue }
        $k = $line.Substring(0, $idx).Trim()
        $v = $line.Substring($idx + 1).Trim().Trim('"').Trim("'")
        $map[$k] = $v
    }
    return $map
}

function Test-IsTrue([string]$val) {
    if (-not $val) { return $false }
    return @('1', 'true', 'yes', 'on') -contains $val.Trim().ToLowerInvariant()
}

function Get-LanIPv4 {
    try {
        $route = Get-NetRoute -DestinationPrefix '0.0.0.0/0' |
            Sort-Object RouteMetric, InterfaceMetric |
            Select-Object -First 1
        if ($route) {
            $ip = Get-NetIPAddress -InterfaceIndex $route.InterfaceIndex -AddressFamily IPv4 |
                Where-Object { $_.IPAddress -notlike '127.*' -and $_.IPAddress -notlike '169.254.*' } |
                Select-Object -First 1 -ExpandProperty IPAddress
            if ($ip) { return $ip }
        }
        $fallback = Get-NetIPAddress -AddressFamily IPv4 |
            Where-Object { $_.IPAddress -notlike '127.*' -and $_.IPAddress -notlike '169.254.*' } |
            Select-Object -First 1 -ExpandProperty IPAddress
        if ($fallback) { return $fallback }
    } catch {}
    return $null
}

$cfg          = Read-DotEnv
$Port         = if ($cfg['PORT']) { $cfg['PORT'] } else { '7000' }
$BindAddr     = if ($cfg['BIND_ADDR']) { $cfg['BIND_ADDR'] } else { '0.0.0.0' }
$SecretKey    = $cfg['SECRET_KEY']
$PublicMode   = Test-IsTrue $cfg['PUBLIC_MODE']
$DirectMode   = if ($PublicMode) { $true } else { Test-IsTrue $cfg['DIRECT_LINK_MODE'] }
$UltraFast    = Test-IsTrue $cfg['ULTRA_FAST_MODE']
$EnableTunnel = ($env:DISABLE_TUNNEL -ne '1') -and (-not (Test-Path $NoTunnelFlag)) -and (Test-Path $CloudflaredPath)

$BasePrefix = if ($PublicMode) { '' } else { "/$SecretKey" }
$HealthUrl  = "http://127.0.0.1:$Port$BasePrefix/health"
$LocalBase  = "http://127.0.0.1:$Port$BasePrefix"

function Get-ManagedAddonProcs {
    Get-CimInstance Win32_Process -Filter "Name='moviebox-stremio-addon.exe'" |
        Where-Object { $_.ExecutablePath -eq $BinPath }
}

function Get-ForeignAddonProcs {
    Get-CimInstance Win32_Process -Filter "Name='moviebox-stremio-addon.exe'" |
        Where-Object { $_.ExecutablePath -ne $BinPath }
}

function Get-ManagedTunnelProcs {
    Get-CimInstance Win32_Process -Filter "Name='cloudflared.exe'" |
        Where-Object {
            $_.ExecutablePath -eq $CloudflaredPath -and $_.CommandLine -like "*127.0.0.1:$Port*"
        }
}

function Test-UrlHealthy([string]$Url) {
    if (-not $Url) { return $false }
    if (Get-Command curl.exe) {
        $null = & curl.exe -fsS --max-time 4 $Url 2>$null
        return ($LASTEXITCODE -eq 0)
    }
    try {
        $r = Invoke-WebRequest -Uri $Url -TimeoutSec 4 -UseBasicParsing
        return ($r.StatusCode -eq 200)
    } catch {
        return $false
    }
}

function Test-AddonHealthy {
    return (Test-UrlHealthy $HealthUrl)
}

function Test-TunnelDnsReady([string]$TunnelUrl) {
    if (-not $TunnelUrl) { return $false }
    try {
        $u = [Uri]$TunnelUrl
        $q = "https://cloudflare-dns.com/dns-query?name=$($u.Host)&type=A"
        $resp = Invoke-RestMethod -Uri $q -Headers @{ Accept = 'application/dns-json' } -TimeoutSec 4
        return ($resp.Status -eq 0 -and $resp.Answer -and $resp.Answer.Count -gt 0)
    } catch {
        return $false
    }
}

function Read-TunnelLogState {
    $url = $null
    $registered = $false
    foreach ($f in @($TunnelErrPath, $TunnelLogPath)) {
        if (Test-Path $f) {
            $content = Get-Content -Path $f -Raw
            if (-not $url -and $content -match '(https://[a-z0-9-]+\.trycloudflare\.com)') {
                $url = $Matches[1]
            }
            if ($content -match 'Registered tunnel connection') {
                $registered = $true
            }
        }
    }
    return @{ Url = $url; Registered = $registered }
}

function Read-TunnelUrl {
    return (Read-TunnelLogState).Url
}

function Start-AndVerifyTunnel {
    # Single tunnel attempt -- killing & recreating resets Cloudflare's trycloudflare.com DNS propagation timer.
    # Always check Cloudflare DoH JSON FIRST before touching OS DNS so Windows/router never caches NXDOMAIN.
    Remove-Item $TunnelLogPath, $TunnelErrPath -Force
    if (-not $Quiet) {
        Write-Host '[*] Starting Cloudflare HTTPS Tunnel (waiting for registration + DNS propagation)...' -ForegroundColor Cyan
    }
    $tProc = Start-Process -FilePath $CloudflaredPath `
        -ArgumentList @('tunnel', '--no-autoupdate', '--url', "http://127.0.0.1:$Port") `
        -WorkingDirectory $InstallDir `
        -WindowStyle Hidden `
        -RedirectStandardOutput $TunnelLogPath `
        -RedirectStandardError $TunnelErrPath `
        -PassThru

    $tUrl = $null
    $reg = $false
    for ($i = 0; $i -lt 40; $i++) {
        Start-Sleep -Milliseconds 500
        if ($tProc.HasExited) { break }
        $st = Read-TunnelLogState
        if ($st.Url) { $tUrl = $st.Url }
        if ($st.Registered) { $reg = $true }
        if ($tUrl -and $reg) { break }
    }
    if (-not $tUrl) {
        return @{ Url = $null; Verified = $false; DnsReady = $false }
    }

    $dnsReady = $false
    $verified = $false
    for ($w = 0; $w -lt 10; $w++) {
        if ($tProc.HasExited) { break }
        if (Test-TunnelDnsReady $tUrl) {
            $dnsReady = $true
            # Flush local negative cache once authoritative DoH confirms the A record exists
            & ipconfig.exe /flushdns >$null 2>&1
            if (Test-UrlHealthy "$tUrl$BasePrefix/health") {
                $verified = $true
                break
            }
            if (Get-Command curl.exe) {
                $null = & curl.exe -fsS --doh-url https://cloudflare-dns.com/dns-query --max-time 4 "$tUrl$BasePrefix/health" 2>$null
                if ($LASTEXITCODE -eq 0) {
                    $verified = $true
                    break
                }
            }
        }
        if (-not $Quiet -and $w -in @(2, 5, 8)) {
            Write-Host "    Still waiting for Cloudflare DNS to publish $tUrl..." -ForegroundColor DarkGray
        }
        Start-Sleep -Seconds 3
    }
    return @{ Url = $tUrl; Verified = $verified; DnsReady = $dnsReady }
}

function Set-DotEnvValue([string]$Key, [string]$Value) {
    if (-not (Test-Path $EnvPath)) {
        Set-Content -Path $EnvPath -Value "$Key=$Value`r`n" -Encoding UTF8
        return
    }
    $raw = Get-Content -Path $EnvPath -Raw -Encoding UTF8
    $pattern = "(?m)^(\uFEFF?)$([regex]::Escape($Key))=.*$"
    if ($raw -match $pattern) {
        $updated = [regex]::Replace($raw, $pattern, "`$1$Key=$Value")
    } else {
        if ($raw -and -not $raw.EndsWith("`n")) { $raw += "`r`n" }
        $updated = "$raw$Key=$Value`r`n"
    }
    Set-Content -Path $EnvPath -Value $updated -NoNewline -Encoding UTF8
}

function Stop-ManagedAddonOnly {
    $aProcs = @(Get-ManagedAddonProcs)
    foreach ($p in $aProcs) {
        Stop-Process -Id $p.ProcessId -Force
    }
    Start-Sleep -Milliseconds 400
}

function Stop-Managed {
    Stop-ManagedAddonOnly
    $tProcs = @(Get-ManagedTunnelProcs)
    foreach ($p in $tProcs) {
        Stop-Process -Id $p.ProcessId -Force
    }
    Start-Sleep -Milliseconds 200
}

function Start-Managed {
    if (-not (Test-Path $BinPath)) {
        if (-not $Quiet) { Write-Host "[!] Binary not found at $BinPath" -ForegroundColor Red }
        exit 1
    }

    $foreign = @(Get-ForeignAddonProcs)
    $addonHealthy = Test-AddonHealthy
    $managedAddon = @(Get-ManagedAddonProcs)

    if (-not $addonHealthy -and $managedAddon.Count -eq 0) {
        if (-not $Quiet) { Write-Host '[*] Starting MovieBox Stremio Addon in the background...' -ForegroundColor Cyan }
        Start-Process -FilePath $BinPath `
            -WorkingDirectory $InstallDir `
            -WindowStyle Hidden `
            -RedirectStandardOutput $LogPath `
            -RedirectStandardError $ErrLogPath | Out-Null

        for ($i = 0; $i -lt 16; $i++) {
            Start-Sleep -Milliseconds 500
            if (Test-AddonHealthy) { $addonHealthy = $true; break }
        }
        $managedAddon = @(Get-ManagedAddonProcs)
    } elseif ($managedAddon.Count -eq 0 -and $foreign.Count -gt 0 -and -not $Quiet) {
        Write-Host "[!] Another moviebox-stremio-addon instance is already answering on port $Port (PID $($foreign[0].ProcessId))." -ForegroundColor Yellow
    }

    $tunnelUrl = $null
    $tunnelVerified = $false
    if ($EnableTunnel) {
        $managedTunnel = @(Get-ManagedTunnelProcs)
        if ($managedTunnel.Count -eq 0) {
            $res = Start-AndVerifyTunnel
            $tunnelUrl = $res.Url
            $tunnelVerified = $res.Verified
        } else {
            $tunnelUrl = Read-TunnelUrl
            if ($tunnelUrl -and (Test-TunnelDnsReady $tunnelUrl)) {
                $tunnelVerified = (Test-UrlHealthy "$tunnelUrl$BasePrefix/health")
                if (-not $tunnelVerified -and (Get-Command curl.exe)) {
                    $null = & curl.exe -fsS --doh-url https://cloudflare-dns.com/dns-query --max-time 4 "$tunnelUrl$BasePrefix/health" 2>$null
                    $tunnelVerified = ($LASTEXITCODE -eq 0)
                }
            }
        }
    }

    $LocalManifest = "$LocalBase/manifest.json"
    if ($tunnelUrl) {
        Set-Content -Path $UrlFilePath -Value "$tunnelUrl$BasePrefix/manifest.json" -Encoding UTF8
    } else {
        Set-Content -Path $UrlFilePath -Value $LocalManifest -Encoding UTF8
    }

    if (-not $Quiet) {
        Show-Summary -AddonHealthy $addonHealthy -TunnelUrl $tunnelUrl -TunnelVerified $tunnelVerified -ManagedAddon $managedAddon -ForeignAddon $foreign
    }
}

function Show-Summary {
    param($AddonHealthy, $TunnelUrl, $TunnelVerified, $ManagedAddon, $ForeignAddon)
    $LanIp = Get-LanIPv4
    $tProcs = @(Get-ManagedTunnelProcs)
    $statusText = if ($AddonHealthy) { 'Running' } else { 'Not responding (check addon logs)' }
    $pidText = if ($ManagedAddon.Count -gt 0) {
        "PID $($ManagedAddon[0].ProcessId)"
    } elseif ($ForeignAddon.Count -gt 0) {
        "External PID $($ForeignAddon[0].ProcessId)"
    } else {
        'not running'
    }
    $color = if ($AddonHealthy) { 'Green' } else { 'Yellow' }

    Write-Host ''
    Write-Host '============================================================' -ForegroundColor $color
    Write-Host " MovieBox Stremio Addon: $statusText ($pidText, ${BindAddr}:$Port)" -ForegroundColor $color
    Write-Host " Mode: ULTRA_FAST_MODE=$($UltraFast.ToString().ToLowerInvariant()) | DIRECT_LINK_MODE=$($DirectMode.ToString().ToLowerInvariant()) | PUBLIC_MODE=$($PublicMode.ToString().ToLowerInvariant())" -ForegroundColor Gray
    if ($TunnelUrl -and $TunnelVerified) {
        $tPidStr = if ($tProcs.Count -gt 0) { "Tunnel PID $($tProcs[0].ProcessId)" } else { 'Tunnel active' }
        Write-Host ''
        Write-Host ' [BEST] Universal HTTPS URL (Verified OK - Stremio & Nuvio on PC, Phone, TV):' -ForegroundColor Cyan
        Write-Host "   $TunnelUrl$BasePrefix/manifest.json" -ForegroundColor White
        Write-Host "   ($tPidStr - free Quick Tunnel URL resets on reboot)" -ForegroundColor DarkGray
        Write-Host ''
    } elseif ($TunnelUrl -and -not $TunnelVerified) {
        Write-Host ''
        Write-Host ' [!] Cloudflare Quick Tunnel registered, waiting for trycloudflare.com DNS (~2-5 min):' -ForegroundColor Yellow
        Write-Host "     $TunnelUrl$BasePrefix/manifest.json" -ForegroundColor DarkGray
        Write-Host '     Keep this tunnel running (do NOT run addon restart, which resets the DNS timer!).' -ForegroundColor Yellow
        Write-Host '     Check in ~2 min with: addon status   (then run: ipconfig /flushdns if browser still fails)' -ForegroundColor Gray
        Write-Host '     For instant permanent HTTPS without trycloudflare.com lag, use Tailscale Funnel (README).' -ForegroundColor Gray
        Write-Host ''
    } elseif ($EnableTunnel -and $Action -ne 'status' -and $Action -ne 'url') {
        Write-Host " [!] Tunnel URL not ready yet. Check: $TunnelErrPath" -ForegroundColor Yellow
    } elseif ($EnableTunnel -and $tProcs.Count -eq 0) {
        Write-Host ' [!] Tunnel is stopped. Run: addon' -ForegroundColor Yellow
    }
    Write-Host " This PC URL (Stremio/Nuvio) : $LocalBase/manifest.json" -ForegroundColor White
    if ($LanIp -and $BindAddr -eq '0.0.0.0') {
        Write-Host " Home Wi-Fi LAN (Nuvio/HTTP) : http://${LanIp}:${Port}$BasePrefix/manifest.json" -ForegroundColor Gray
    }
    Write-Host " Health Check                : $HealthUrl" -ForegroundColor Gray
    Write-Host " Saved URL file              : $UrlFilePath" -ForegroundColor Gray
    Write-Host " Logs                        : $LogPath" -ForegroundColor Gray
    Write-Host ''
    Write-Host ' Commands: addon (start/links) | addon fast | addon restart | addon stop | addon status | addon logs' -ForegroundColor Cyan
    if (-not $PublicMode) {
        Write-Host ' Privacy : Keep your manifest URL private (it contains your SECRET_KEY).' -ForegroundColor Yellow
    }
    Write-Host '============================================================' -ForegroundColor $color
}

switch ($Action) {
    'stop' {
        Stop-Managed
        if (-not $Quiet) { Write-Host '[OK] Stopped MovieBox Stremio Addon and managed tunnel.' -ForegroundColor Green }
    }
    'restart' {
        Stop-Managed
        Start-Managed
    }
    { $_ -in @('status', 'url') } {
        $healthy = Test-AddonHealthy
        $tUrl = if ($EnableTunnel -and @(Get-ManagedTunnelProcs).Count -gt 0) { Read-TunnelUrl } else { $null }
        $tVer = $false
        if ($tUrl -and (Test-TunnelDnsReady $tUrl)) {
            $tVer = Test-UrlHealthy "$tUrl$BasePrefix/health"
            if (-not $tVer -and (Get-Command curl.exe)) {
                $null = & curl.exe -fsS --doh-url https://cloudflare-dns.com/dns-query --max-time 4 "$tUrl$BasePrefix/health" 2>$null
                $tVer = ($LASTEXITCODE -eq 0)
            }
        }
        Show-Summary -AddonHealthy $healthy -TunnelUrl $tUrl -TunnelVerified $tVer -ManagedAddon @(Get-ManagedAddonProcs) -ForeignAddon @(Get-ForeignAddonProcs)
    }
    'fast' {
        $next = -not $UltraFast
        $nextStr = if ($next) { 'true' } else { 'false' }
        Set-DotEnvValue -Key 'ULTRA_FAST_MODE' -Value $nextStr
        $UltraFast = $next
        $label = if ($next) { 'ON (VidRock + Vidora Prism + MovySX only)' } else { 'OFF (all active providers)' }
        if (-not $Quiet) { Write-Host "[*] ULTRA_FAST_MODE -> $nextStr -- $label" -ForegroundColor Cyan }
        Stop-ManagedAddonOnly
        Start-Managed
    }
    'logs' {
        Write-Host "=== addon.log ($LogPath) ===" -ForegroundColor Cyan
        if (Test-Path $LogPath) { Get-Content -Path $LogPath -Tail 40 } else { Write-Host '(empty)' }
        if ((Test-Path $ErrLogPath) -and (Get-Item $ErrLogPath).Length -gt 0) {
            Write-Host "=== addon.err.log ($ErrLogPath) ===" -ForegroundColor Yellow
            Get-Content -Path $ErrLogPath -Tail 30
        }
        if ((Test-Path $TunnelErrPath) -and (Get-Item $TunnelErrPath).Length -gt 0) {
            Write-Host "=== tunnel.err.log ($TunnelErrPath) ===" -ForegroundColor Cyan
            Get-Content -Path $TunnelErrPath -Tail 20
        }
    }
    default {
        Start-Managed
    }
}
'@
Set-Content -Path $AddonPs1Path -Value $addonPs1Content -Encoding UTF8

# Install `addon.cmd` shim into $InstallDir\bin and add to User PATH (no admin required)
$cmdContent = "@echo off`r`npowershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$AddonPs1Path`" %*`r`n"
Set-Content -Path $AddonCmdPath -Value $cmdContent -Encoding ASCII

$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
$pathParts = @()
if ($userPath) { $pathParts = $userPath -split ';' | Where-Object { $_ -ne '' } }
$alreadyInUserPath = $pathParts | Where-Object { $_.TrimEnd('\') -ieq $BinShimDir.TrimEnd('\') }
if (-not $alreadyInUserPath) {
    $newUserPath = (@($pathParts) + $BinShimDir) -join ';'
    [Environment]::SetEnvironmentVariable('Path', $newUserPath, 'User')
    Write-Host "[OK] Added 'addon' command to your User PATH ($BinShimDir)" -ForegroundColor Green
}
if (-not (($env:PATH -split ';') | Where-Object { $_.TrimEnd('\') -ieq $BinShimDir.TrimEnd('\') })) {
    $env:PATH = "$BinShimDir;$env:PATH"
}

# Save a silent startup launcher script delegating to addon.ps1
$launcherContent = @"
`$ErrorActionPreference = 'SilentlyContinue'
& '$AddonPs1Path' restart -Quiet
"@
Set-Content -Path $LauncherPath -Value $launcherContent -Encoding UTF8

$startupConfigured = $false
if ($EnableStartup -and $StartupDir) {
    try {
        $ws = New-Object -ComObject WScript.Shell
        $sc = $ws.CreateShortcut($StartupShortcut)
        $sc.TargetPath = 'powershell.exe'
        $sc.Arguments = "-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$LauncherPath`""
        $sc.WorkingDirectory = $InstallDir
        $sc.Description = 'MovieBox Stremio Addon (background server & HTTPS tunnel)'
        $sc.WindowStyle = 7
        $sc.Save()
        $startupConfigured = $true
        Write-Host "[OK] Enabled Windows Startup shortcut (no admin): $StartupShortcut" -ForegroundColor Green
    } catch {
        Write-Host "[!] Could not create Startup shortcut ($($_.Exception.Message))." -ForegroundColor Yellow
    }
}

# Start server + tunnel and print full links via addon.ps1
& $AddonPs1Path start
Write-Host ''
Write-Host ' [TIP] Anytime the server stops or you need your links again, just type:  addon' -ForegroundColor Cyan
Write-Host '       (Open a new PowerShell/CMD window if needed after first install.)' -ForegroundColor DarkGray
if ($startupConfigured) {
    Write-Host "       Auto-start on login: Enabled (remove: Remove-Item '$StartupShortcut')" -ForegroundColor Gray
}
if ($BindAddr -eq '0.0.0.0' -and -not $fwConfigured -and -not $EnableTunnel) {
    Write-Host ' [!] If LAN devices cannot connect, run once in Admin PowerShell:' -ForegroundColor Yellow
    Write-Host '     New-NetFirewallRule -DisplayName "MovieBox Stremio Addon" -Direction Inbound -Protocol TCP -LocalPort 7000 -Profile Private -Action Allow' -ForegroundColor Yellow
}
Write-Host '       Re-run the installer anytime to update to the latest version.' -ForegroundColor Gray
