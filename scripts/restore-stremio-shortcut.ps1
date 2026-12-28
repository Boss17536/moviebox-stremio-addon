
$ErrorActionPreference = 'Stop'

$InstallDir = Join-Path $env:LOCALAPPDATA 'moviebox-stremio-addon'
$BackupDir = Join-Path $InstallDir 'stremio-launcher-backup'
$BackupFile = Join-Path $BackupDir 'shortcut-backup.json'
$StartupBackup = Join-Path $BackupDir 'MovieBox-Stremio-Startup.lnk'

if (-not (Test-Path -LiteralPath $BackupFile)) {
    Write-Host 'No launcher backup was found. Nothing to restore.' -ForegroundColor Yellow
    Read-Host 'Press Enter to close'
    exit
}

$Data = Get-Content -LiteralPath $BackupFile -Raw | ConvertFrom-Json

if (-not (Test-Path -LiteralPath $Data.ShortcutPath)) {
    throw "Original Stremio shortcut not found: $($Data.ShortcutPath)"
}

$Shell = New-Object -ComObject WScript.Shell
$Shortcut = $Shell.CreateShortcut($Data.ShortcutPath)

$Shortcut.TargetPath = $Data.TargetPath
$Shortcut.Arguments = $Data.Arguments
$Shortcut.WorkingDirectory = $Data.WorkingDirectory
$Shortcut.IconLocation = $Data.IconLocation
$Shortcut.Description = $Data.Description
$Shortcut.WindowStyle = $Data.WindowStyle
$Shortcut.Hotkey = $Data.Hotkey
$Shortcut.Save()

if ($Data.StartupShortcutExisted -and (Test-Path -LiteralPath $StartupBackup)) {
    Copy-Item -LiteralPath $StartupBackup -Destination $Data.StartupShortcut -Force
    Write-Host 'Original MovieBox Startup shortcut restored.' -ForegroundColor Green
}
elseif (-not $Data.StartupShortcutExisted -and (Test-Path -LiteralPath $Data.StartupShortcut)) {
    Remove-Item -LiteralPath $Data.StartupShortcut -Force
}

Remove-Item -LiteralPath $BackupDir -Recurse -Force

Write-Host ''
Write-Host 'Original Stremio shortcut restored successfully.' -ForegroundColor Green
Read-Host 'Press Enter to close'
