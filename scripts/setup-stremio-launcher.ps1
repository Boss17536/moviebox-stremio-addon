
$ErrorActionPreference = 'Stop'

Add-Type -AssemblyName System.Windows.Forms

$InstallDir = Join-Path $env:LOCALAPPDATA 'moviebox-stremio-addon'
$BackupDir = Join-Path $InstallDir 'stremio-launcher-backup'
$BackupFile = Join-Path $BackupDir 'shortcut-backup.json'
$SetupMarker = Join-Path $BackupDir 'setup-complete'
$CurrentUrlFile = Join-Path $InstallDir 'current-url.txt'
$InstallerScript = Join-Path $PSScriptRoot 'install-windows.ps1'
$RuntimeSource = Join-Path $PSScriptRoot 'launch-stremio-with-moviebox.ps1'
$RuntimeTarget = Join-Path $InstallDir 'launch-stremio-with-moviebox.ps1'
$StartupDir = [Environment]::GetFolderPath('Startup')
$StartupShortcut = Join-Path $StartupDir 'MovieBox Stremio Addon.lnk'
$KnownShortcut = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Stremio.lnk'

function Find-Executable {
    param(
        [string]$Description,
        [string[]]$Candidates
    )

    foreach ($Candidate in $Candidates) {
        if ($Candidate -and (Test-Path -LiteralPath $Candidate -PathType Leaf)) {
            return (Get-Item -LiteralPath $Candidate).FullName
        }
    }

    Write-Host "$Description was not found automatically." -ForegroundColor Yellow

    $Dialog = New-Object System.Windows.Forms.OpenFileDialog
    $Dialog.Title = "Select $Description"
    $Dialog.Filter = 'Executable files (*.exe)|*.exe'
    $Dialog.CheckFileExists = $true

    if ($Dialog.ShowDialog() -ne [System.Windows.Forms.DialogResult]::OK) {
        throw "$Description selection cancelled."
    }

    return $Dialog.FileName
}

function Get-AddonUrl {
    param([string]$EnvPath)

    if (-not (Test-Path -LiteralPath $EnvPath -PathType Leaf)) {
        throw "MovieBox configuration not found: $EnvPath"
    }

    $EnvContent = Get-Content -LiteralPath $EnvPath

    $SecretLine = $EnvContent | Where-Object { $_ -match '^\s*SECRET_KEY\s*=' } | Select-Object -First 1
    $PortLine = $EnvContent | Where-Object { $_ -match '^\s*PORT\s*=' } | Select-Object -First 1

    if (-not $SecretLine) {
        throw 'SECRET_KEY was not found in MovieBox .env.'
    }

    $Secret = ($SecretLine -replace '^\s*SECRET_KEY\s*=\s*', '').Trim().Trim('"').Trim("'")

    if (-not $Secret) {
        throw 'MovieBox SECRET_KEY is empty.'
    }

    $Port = 7000

    if ($PortLine) {
        $PortValue = ($PortLine -replace '^\s*PORT\s*=\s*', '').Trim().Trim('"').Trim("'")

        if ($PortValue -match '^\d+$') {
            $Port = [int]$PortValue
        }
    }

    if ($Port -lt 1 -or $Port -gt 65535) {
        throw "Invalid MovieBox port: $Port"
    }

    return "http://127.0.0.1:$Port/$Secret/manifest.json"
}

function Set-ShortcutProperties {
    param($Shortcut, $Data)

    $Shortcut.TargetPath = $Data.TargetPath
    $Shortcut.Arguments = $Data.Arguments
    $Shortcut.WorkingDirectory = $Data.WorkingDirectory
    $Shortcut.IconLocation = $Data.IconLocation
    $Shortcut.Description = $Data.Description
    $Shortcut.WindowStyle = $Data.WindowStyle
    $Shortcut.Hotkey = $Data.Hotkey
    $Shortcut.Save()
}

function Install-MovieBox {
    if (-not (Test-Path -LiteralPath $InstallerScript -PathType Leaf)) {
        throw "MovieBox installer is missing: $InstallerScript"
    }

    $Running = @(Get-Process -Name 'moviebox-stremio-addon' -ErrorAction SilentlyContinue)

    if ($Running.Count -gt 0) {
        throw 'MovieBox is already running. Close it before installing.'
    }

    Write-Host ''
    Write-Host 'Installing MovieBox...' -ForegroundColor Cyan
    Write-Host 'The complete installer output will appear below.' -ForegroundColor Gray
    Write-Host ''

    $Variables = @{
        LOCAL_ONLY = $env:LOCAL_ONLY
        DISABLE_TUNNEL = $env:DISABLE_TUNNEL
        NO_STARTUP = $env:NO_STARTUP
    }

    try {
        $env:LOCAL_ONLY = '1'
        $env:DISABLE_TUNNEL = '1'
        $env:NO_STARTUP = '1'

        $InstallerPowerShell = Join-Path $PSHOME 'powershell.exe'

        & $InstallerPowerShell -NoProfile -ExecutionPolicy Bypass -File $InstallerScript

        if ($LASTEXITCODE -ne 0) {
            throw "MovieBox installer failed with exit code $LASTEXITCODE."
        }
    }
    finally {
        foreach ($Name in $Variables.Keys) {
            [Environment]::SetEnvironmentVariable($Name, $Variables[$Name], 'Process')
        }
    }

    $InstalledExe = Join-Path $InstallDir 'moviebox-stremio-addon.exe'
    $InstalledEnv = Join-Path $InstallDir '.env'

    if (-not (Test-Path -LiteralPath $InstalledExe -PathType Leaf)) {
        throw 'MovieBox executable is missing after installation.'
    }

    if (-not (Test-Path -LiteralPath $InstalledEnv -PathType Leaf)) {
        throw 'MovieBox configuration is missing after installation.'
    }

    $Processes = @(
        Get-CimInstance Win32_Process -Filter "Name='moviebox-stremio-addon.exe'" |
            Where-Object {
                $_.ExecutablePath -and
                [string]::Equals($_.ExecutablePath, $InstalledExe, [System.StringComparison]::OrdinalIgnoreCase)
            }
    )

    foreach ($Process in $Processes) {
        Stop-Process -Id $Process.ProcessId -Force -ErrorAction SilentlyContinue
    }

    Start-Sleep -Milliseconds 500

    Write-Host '[OK] MovieBox installation completed.' -ForegroundColor Green
}

function Find-StremioShortcut {
    if (Test-Path -LiteralPath $BackupFile -PathType Leaf) {
        $ExistingBackup = Get-Content -LiteralPath $BackupFile -Raw | ConvertFrom-Json

        if ($ExistingBackup.ShortcutPath -and (Test-Path -LiteralPath $ExistingBackup.ShortcutPath -PathType Leaf)) {
            Write-Host 'Using the previously backed-up Stremio shortcut.' -ForegroundColor Green
            return $ExistingBackup.ShortcutPath
        }
    }

    if (Test-Path -LiteralPath $KnownShortcut -PathType Leaf) {
        Write-Host 'Found the original Stremio shortcut.' -ForegroundColor Green
        return $KnownShortcut
    }

    $Shell = New-Object -ComObject WScript.Shell

    $SearchDirs = @(
        [Environment]::GetFolderPath('Desktop'),
        [Environment]::GetFolderPath('CommonDesktopDirectory'),
        [Environment]::GetFolderPath('Programs'),
        (Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs'),
        (Join-Path $env:ProgramData 'Microsoft\Windows\Start Menu\Programs')
    ) | Where-Object { $_ -and (Test-Path -LiteralPath $_) } | Select-Object -Unique

    $Shortcuts = @(
        foreach ($Directory in $SearchDirs) {
            Get-ChildItem -LiteralPath $Directory -Filter '*.lnk' -File -Recurse -ErrorAction SilentlyContinue |
                ForEach-Object {
                    try {
                        $Link = $Shell.CreateShortcut($_.FullName)

                        if ($_.BaseName -match 'stremio' -or $Link.TargetPath -match 'stremio') {
                            [PSCustomObject]@{
                                Path = $_.FullName
                                Target = $Link.TargetPath
                            }
                        }
                    }
                    catch {}
                }
        }
    ) | Sort-Object Path -Unique

    if ($Shortcuts.Count -eq 1) {
        return $Shortcuts[0].Path
    }

    if ($Shortcuts.Count -gt 1) {
        Write-Host ''
        Write-Host 'Multiple Stremio shortcuts found:' -ForegroundColor Yellow

        for ($i = 0; $i -lt $Shortcuts.Count; $i++) {
            Write-Host "[$($i + 1)] $($Shortcuts[$i].Path)"
        }

        $Choice = 0

        while ($Choice -lt 1 -or $Choice -gt $Shortcuts.Count) {
            $Answer = Read-Host 'Choose the original Stremio shortcut'

            if (-not [int]::TryParse($Answer, [ref]$Choice)) {
                $Choice = 0
            }
        }

        return $Shortcuts[$Choice - 1].Path
    }

    Write-Host 'No Stremio shortcut found automatically.' -ForegroundColor Yellow

    $Dialog = New-Object System.Windows.Forms.OpenFileDialog
    $Dialog.Title = 'Select your existing Stremio shortcut'
    $Dialog.Filter = 'Windows shortcuts (*.lnk)|*.lnk'
    $Dialog.CheckFileExists = $true

    if ($Dialog.ShowDialog() -ne [System.Windows.Forms.DialogResult]::OK) {
        throw 'Stremio shortcut selection cancelled.'
    }

    return $Dialog.FileName
}

Write-Host ''
Write-Host 'MovieBox On-Demand Stremio Launcher Setup' -ForegroundColor Cyan
Write-Host '----------------------------------------' -ForegroundColor Cyan

if (-not (Test-Path -LiteralPath $RuntimeSource -PathType Leaf)) {
    throw "Runtime script is missing: $RuntimeSource"
}

$AddonExe = Join-Path $InstallDir 'moviebox-stremio-addon.exe'
$EnvFile = Join-Path $InstallDir '.env'

if (-not (Test-Path -LiteralPath $AddonExe -PathType Leaf) -or
    -not (Test-Path -LiteralPath $EnvFile -PathType Leaf)) {
    Install-MovieBox
}

if (-not (Test-Path -LiteralPath $AddonExe -PathType Leaf)) {
    throw 'MovieBox executable was not found.'
}

$AddonUrl = Get-AddonUrl $EnvFile

New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
Set-Content -LiteralPath $CurrentUrlFile -Value $AddonUrl -Encoding UTF8

$StremioExe = Find-Executable 'Stremio executable' @(
    (Join-Path $env:LOCALAPPDATA 'Programs\Stremio\stremio-shell-ng.exe'),
    (Join-Path $env:ProgramFiles 'Stremio\stremio-shell-ng.exe'),
    (Join-Path ${env:ProgramFiles(x86)} 'Stremio\stremio-shell-ng.exe')
)

$ShortcutPath = Find-StremioShortcut
$Shell = New-Object -ComObject WScript.Shell
$Original = $Shell.CreateShortcut($ShortcutPath)

if (-not (Test-Path -LiteralPath $Original.TargetPath -PathType Leaf)) {
    throw "The selected shortcut target does not exist: $($Original.TargetPath)"
}

$ExistingBackup = $null

if (Test-Path -LiteralPath $BackupFile -PathType Leaf) {
    $ExistingBackup = Get-Content -LiteralPath $BackupFile -Raw | ConvertFrom-Json

    if (-not $ExistingBackup.TargetPath) {
        throw 'The existing shortcut backup is invalid. It has been preserved.'
    }

    $OriginalData = $ExistingBackup
    Write-Host 'Preserving existing shortcut backup.' -ForegroundColor Green
}
else {
    $OriginalData = [PSCustomObject]@{
        ShortcutPath = $ShortcutPath
        TargetPath = $Original.TargetPath
        Arguments = $Original.Arguments
        WorkingDirectory = $Original.WorkingDirectory
        IconLocation = $Original.IconLocation
        Description = $Original.Description
        WindowStyle = $Original.WindowStyle
        Hotkey = $Original.Hotkey
        StartupShortcut = $StartupShortcut
        StartupShortcutExisted = (Test-Path -LiteralPath $StartupShortcut)
    }

    New-Item -ItemType Directory -Path $BackupDir -Force | Out-Null

    if ($OriginalData.StartupShortcutExisted) {
        Copy-Item -LiteralPath $StartupShortcut -Destination (Join-Path $BackupDir 'MovieBox-Stremio-Startup.lnk') -Force
    }

    $OriginalData | ConvertTo-Json -Depth 5 |
        Set-Content -LiteralPath $BackupFile -Encoding UTF8
}

$CurrentTarget = (Resolve-Path -LiteralPath $Original.TargetPath).Path
$ExpectedStremio = (Resolve-Path -LiteralPath $StremioExe).Path

if (-not [string]::Equals($CurrentTarget, $ExpectedStremio, [System.StringComparison]::OrdinalIgnoreCase)) {
    $IsOurLauncher = $Original.TargetPath -match 'powershell\.exe$' -and
        $Original.Arguments -match 'launch-stremio-with-moviebox\.ps1'

    if (-not $IsOurLauncher) {
        throw 'Shortcut target validation failed. No shortcut changes were made.'
    }
}

Copy-Item -LiteralPath $RuntimeSource -Destination $RuntimeTarget -Force

$PowerShellExe = Join-Path $PSHOME 'powershell.exe'
$RuntimeArguments = "-NoProfile -ExecutionPolicy Bypass -File `"$RuntimeTarget`" -StremioExe `"$StremioExe`" -AddonExe `"$AddonExe`""

try {
    $Original.TargetPath = $PowerShellExe
    $Original.Arguments = $RuntimeArguments
    $Original.WorkingDirectory = $InstallDir
    $Original.Description = 'Stremio with on-demand MovieBox addon'
    $Original.IconLocation = "$StremioExe,0"
    $Original.Save()

    if (Test-Path -LiteralPath $StartupShortcut) {
        Remove-Item -LiteralPath $StartupShortcut -Force
    }
}
catch {
    try {
        $Restore = $Shell.CreateShortcut($ShortcutPath)
        Set-ShortcutProperties $Restore $OriginalData
    }
    catch {
        Write-Warning "Automatic shortcut restoration failed. Backup preserved at $BackupFile"
    }

    throw
}

Set-Content -LiteralPath $SetupMarker -Value (Get-Date -Format o) -Encoding UTF8

Write-Host ''
Write-Host '========================================' -ForegroundColor Green
Write-Host 'SETUP COMPLETED SUCCESSFULLY' -ForegroundColor Green
Write-Host '========================================' -ForegroundColor Green
Write-Host ''
Write-Host "Modified shortcut: $ShortcutPath"
Write-Host "MovieBox executable: $AddonExe"
Write-Host "Stremio executable: $StremioExe"
Write-Host "Addon URL saved to: $CurrentUrlFile"
Write-Host "Original shortcut backup: $BackupFile"
Write-Host ''
Write-Host 'You can now launch Stremio using your original shortcut.'
Write-Host 'MovieBox will start on demand and stop when Stremio closes.'
Write-Host ''
Write-Host 'To undo these changes, run restore-stremio-shortcut.bat.'
