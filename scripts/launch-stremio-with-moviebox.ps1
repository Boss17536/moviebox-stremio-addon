
param(
    [Parameter(Mandatory = $true)]
    [string]$StremioExe,

    [Parameter(Mandatory = $true)]
    [string]$AddonExe
)

$ErrorActionPreference = 'Stop'
$InstallDir = Split-Path -Parent $AddonExe
$LogFile = Join-Path $InstallDir 'on-demand-launcher.log'
$EnvFile = Join-Path $InstallDir '.env'
$AddonProcess = $null
$StartedAddon = $false

function Write-Log {
    param([string]$Message)
    $Line = "$(Get-Date -Format 'yyyy-MM-dd HH:mm:ss') $Message"
    Write-Host $Message
    Add-Content -LiteralPath $LogFile -Value $Line
}

function Get-AddonUrl {
    $Secret = $null
    $Port = '7000'

    foreach ($Line in Get-Content -LiteralPath $EnvFile) {
        if ($Line -match '^\s*SECRET_KEY\s*=\s*(.*?)\s*$') {
            $Secret = $Matches[1].Trim('"').Trim("'")
        }
        if ($Line -match '^\s*PORT\s*=\s*(.*?)\s*$') {
            $Port = $Matches[1].Trim('"').Trim("'")
        }
    }

    if (-not $Secret) {
        throw 'SECRET_KEY was not found in the MovieBox .env file.'
    }

    return "http://127.0.0.1:$Port/$Secret/manifest.json"
}

function Get-AddonProcess {
    Get-CimInstance Win32_Process -Filter "Name='moviebox-stremio-addon.exe'" |
        Where-Object {
            $_.ExecutablePath -and
            [string]::Equals($_.ExecutablePath, $AddonExe, [System.StringComparison]::OrdinalIgnoreCase)
        }
}

function Stop-OwnAddon {
    if ($StartedAddon -and $AddonProcess) {
        $Current = Get-CimInstance Win32_Process -Filter "ProcessId=$($AddonProcess.Id)" -ErrorAction SilentlyContinue
        if ($Current -and [string]::Equals($Current.ExecutablePath, $AddonExe, [System.StringComparison]::OrdinalIgnoreCase)) {
            Write-Log "Stopping launcher-owned MovieBox process (PID $($AddonProcess.Id))."
            Stop-Process -Id $AddonProcess.Id -Force -ErrorAction SilentlyContinue
        }
    }
}

try {
    if (-not (Test-Path -LiteralPath $StremioExe -PathType Leaf)) {
        throw "Stremio executable not found: $StremioExe"
    }

    if (-not (Test-Path -LiteralPath $AddonExe -PathType Leaf)) {
        throw "MovieBox executable not found: $AddonExe"
    }

    if (-not (Test-Path -LiteralPath $EnvFile -PathType Leaf)) {
        throw 'MovieBox .env file was not found.'
    }

    $AddonUrl = Get-AddonUrl

    Write-Host ''
    Write-Host '========================================'
    Write-Host 'YOUR MOVIEBOX STREMIO ADDON URL'
    Write-Host '========================================'
    Write-Host ''
    Write-Host $AddonUrl
    Write-Host ''
    Write-Host 'Keep this URL private because it contains your secret key.'
    Write-Host ''

    $ExistingStremio = Get-Process -Name 'stremio-shell-ng', 'stremio-runtime' -ErrorAction SilentlyContinue
    if ($ExistingStremio) {
        throw 'Stremio is already running. Close it completely before using this shortcut.'
    }

    $ExistingAddon = @(Get-AddonProcess)

    if ($ExistingAddon.Count -eq 0) {
        Write-Log 'Starting MovieBox addon.'

        $AddonProcess = Start-Process -FilePath $AddonExe -WorkingDirectory $InstallDir -WindowStyle Hidden -RedirectStandardOutput (Join-Path $InstallDir 'addon.log') -RedirectStandardError (Join-Path $InstallDir 'addon.err.log') -PassThru
        $StartedAddon = $true

        Start-Sleep -Seconds 2
        $AddonProcess.Refresh()

        if ($AddonProcess.HasExited) {
            throw 'MovieBox exited immediately. Check addon.err.log.'
        }

        Write-Log "MovieBox started with PID $($AddonProcess.Id)."
    }
    else {
        Write-Log 'MovieBox is already running. Leaving it untouched.'
    }

    Write-Log 'Starting Stremio.'

    Start-Process -FilePath $StremioExe -WorkingDirectory (Split-Path -Parent $StremioExe)

    Write-Log 'Stremio started.'

    $Detected = $false
    $Deadline = (Get-Date).AddSeconds(30)

    while ((Get-Date) -lt $Deadline) {
        if (Get-Process -Name 'stremio-shell-ng', 'stremio-runtime' -ErrorAction SilentlyContinue) {
            $Detected = $true
            break
        }
        Start-Sleep -Milliseconds 500
    }

    if (-not $Detected) {
        throw 'Could not detect Stremio starting.'
    }

    $NoStremioSince = $null

    while ($true) {
        $Running = Get-Process -Name 'stremio-shell-ng', 'stremio-runtime' -ErrorAction SilentlyContinue

        if ($Running) {
            $NoStremioSince = $null
        }
        else {
            if (-not $NoStremioSince) {
                $NoStremioSince = Get-Date
            }

            if (((Get-Date) - $NoStremioSince).TotalSeconds -ge 8) {
                break
            }
        }

        Start-Sleep -Seconds 1
    }

    Write-Log 'Stremio has exited.'
}
catch {
    Write-Log "ERROR: $($_.Exception.Message)"
}
finally {
    Stop-OwnAddon
    Write-Log 'Launcher session ended.'
    Write-Host ''
    Read-Host 'Press Enter to close this window' | Out-Null
}
