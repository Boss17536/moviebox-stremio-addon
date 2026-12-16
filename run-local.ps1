param(
    [switch]$LocalhostOnly,
    [switch]$DebugBuild,
    [int]$Port = 0
)

$ErrorActionPreference = 'Stop'
$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
Set-Location $ScriptDir

function New-RandomHex([int]$Bytes = 32) {
    $buf = New-Object byte[] $Bytes
    [System.Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($buf)
    return ($buf | ForEach-Object { $_.ToString('x2') }) -join ''
}

$envFile = Join-Path $ScriptDir '.env'
if (-not (Test-Path $envFile)) {
    $secret = New-RandomHex 32
    Copy-Item (Join-Path $ScriptDir '.env.example') $envFile
    $content = Get-Content $envFile -Raw
    $content = $content -replace 'SECRET_KEY=change_me_to_random_hex', "SECRET_KEY=$secret"
    Set-Content -Path $envFile -Value $content -NoNewline
    Write-Host "[+] Created .env with freshly generated 64-char SECRET_KEY." -ForegroundColor Green
} else {
    $raw = Get-Content $envFile -Raw
    if ($raw -match 'SECRET_KEY=change_me_to_random_hex') {
        $secret = New-RandomHex 32
        $raw = $raw -replace 'SECRET_KEY=change_me_to_random_hex', "SECRET_KEY=$secret"
        Set-Content -Path $envFile -Value $raw -NoNewline
        Write-Host "[+] Replaced placeholder SECRET_KEY in .env with fresh random secret." -ForegroundColor Green
    }
}

# Parse SECRET_KEY & PORT from .env for printing the exact install URL
$envMap = @{}
foreach ($line in (Get-Content $envFile)) {
    $trimmed = $line.Trim()
    if ($trimmed -and -not $trimmed.StartsWith('#') -and $trimmed.Contains('=')) {
        $k, $v = $trimmed.Split('=', 2)
        $envMap[$k.Trim()] = $v.Trim()
    }
}

$activePort = if ($Port -gt 0) { $Port } elseif ($envMap.ContainsKey('PORT')) { [int]$envMap['PORT'] } else { 7000 }
$secretKey = $envMap['SECRET_KEY']

# Detect primary LAN IPv4 for LG webOS TV
$lanIp = $null
try {
    $lanIp = (Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue |
        Where-Object {
            $_.IPAddress -notlike '127.*' -and
            $_.IPAddress -notlike '169.254.*' -and
            $_.InterfaceAlias -notmatch 'vEthernet|WSL|Loopback|VirtualBox|VMware'
        } |
        Sort-Object -Property InterfaceMetric |
        Select-Object -First 1 -ExpandProperty IPAddress)
} catch {}
if (-not $lanIp) { $lanIp = '127.0.0.1' }

if ($LocalhostOnly) {
    $env:BIND_ADDR = '127.0.0.1'
    $publicBase = "http://127.0.0.1:$activePort"
    $env:PUBLIC_BASE_URL = $publicBase
} else {
    $env:BIND_ADDR = '0.0.0.0'
    if ($envMap.ContainsKey('PUBLIC_BASE_URL') -and $envMap['PUBLIC_BASE_URL']) {
        $publicBase = $envMap['PUBLIC_BASE_URL'].TrimEnd('/')
        $env:PUBLIC_BASE_URL = $publicBase
    } else {
        # Leave PUBLIC_BASE_URL unset so 127.0.0.1 clients get 127.0.0.1 URLs and LAN TV gets LAN IP URLs dynamically
        Remove-Item Env:PUBLIC_BASE_URL -ErrorAction SilentlyContinue
        $publicBase = "http://${lanIp}:${activePort}"
    }
}
$env:PORT = "$activePort"

# Select MSVC if available; otherwise auto-wire MinGW-w64 + stable-x86_64-pc-windows-gnu
$useGnu = $false
if (-not (Get-Command cl.exe -ErrorAction SilentlyContinue)) {
    $useGnu = $true
    if (-not (Get-Command gcc.exe -ErrorAction SilentlyContinue)) {
        $gccItem = Get-ChildItem "$env:LOCALAPPDATA\Microsoft\WinGet\Packages" -Recurse -Filter 'gcc.exe' -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($gccItem) {
            $gccBin = Split-Path $gccItem.FullName
            $env:PATH = "$gccBin;$env:PATH"
        }
    }
}

$profileFlag = if ($DebugBuild) { '' } else { '--release' }
Write-Host "[*] Building moviebox-stremio-addon ($($(if ($DebugBuild) {'debug'} else {'release'})))..." -ForegroundColor Cyan

if ($useGnu) {
    if ($DebugBuild) {
        cargo +stable-x86_64-pc-windows-gnu build --bin moviebox-stremio-addon
    } else {
        cargo +stable-x86_64-pc-windows-gnu build --release --bin moviebox-stremio-addon
    }
    $exePath = Join-Path $ScriptDir "target\x86_64-pc-windows-gnu\$(if ($DebugBuild) {'debug'} else {'release'})\moviebox-stremio-addon.exe"
    if (-not (Test-Path $exePath)) {
        $exePath = Join-Path $ScriptDir "target\$(if ($DebugBuild) {'debug'} else {'release'})\moviebox-stremio-addon.exe"
    }
} else {
    if ($DebugBuild) {
        cargo build --bin moviebox-stremio-addon
    } else {
        cargo build --release --bin moviebox-stremio-addon
    }
    $exePath = Join-Path $ScriptDir "target\$(if ($DebugBuild) {'debug'} else {'release'})\moviebox-stremio-addon.exe"
}

if ($LASTEXITCODE -ne 0) {
    throw "Cargo build failed with exit code $LASTEXITCODE"
}

Write-Host ""
Write-Host "=================================================================" -ForegroundColor DarkCyan
Write-Host " Stremio Install URL (Desktop / Mobile / LG webOS Stremio Origin)" -ForegroundColor Yellow
Write-Host "   $publicBase/$secretKey/manifest.json" -ForegroundColor Green
Write-Host " Health Check:" -ForegroundColor Yellow
Write-Host "   $publicBase/$secretKey/health" -ForegroundColor Cyan
Write-Host " Note: If LG TV cannot connect on LAN, allow TCP port $activePort in Windows Firewall." -ForegroundColor DarkGray
Write-Host "=================================================================" -ForegroundColor DarkCyan
Write-Host ""

& $exePath
