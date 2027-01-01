param(
    [switch]$Rebuild,
    [switch]$Launch
)

$ErrorActionPreference = "Stop"

$RepoRoot = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$BinSrc = Join-Path $RepoRoot "silent-room-eq-optimizer.exe"
$IconSrc = Join-Path $RepoRoot "assets\icon.ico"
$RecordingsSrc = Join-Path $RepoRoot "recordings"

if ($Rebuild -or -not (Test-Path $BinSrc)) {
    Write-Host "Building optimized release binary..."
    Push-Location $RepoRoot
    try {
        blood build --release --opt 3 -o silent-room-eq-optimizer.exe
        if ($LASTEXITCODE -ne 0) { throw "blood build --release --opt 3 failed" }
    } finally {
        Pop-Location
    }
}

$InstallDir = Join-Path $env:LOCALAPPDATA "SilentRoomEQ"
$ExeDest = Join-Path $InstallDir "SilentRoomEQ.exe"
$IconDest = Join-Path $InstallDir "icon.ico"
$RecordingsDest = Join-Path $InstallDir "recordings"

# Stop running installed instance if open so exe can be updated cleanly
Get-Process -Name "SilentRoomEQ" -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 300

New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
New-Item -ItemType Directory -Path $RecordingsDest -Force | Out-Null

Copy-Item -Path $BinSrc -Destination $ExeDest -Force
if (Test-Path $IconSrc) {
    Copy-Item -Path $IconSrc -Destination $IconDest -Force
}

# Migrate existing measurement recordings without overwriting newer user files
if (Test-Path $RecordingsSrc) {
    $copied = 0
    Get-ChildItem -Path $RecordingsSrc -Filter "measurement_*.csv" | ForEach-Object {
        $dst = Join-Path $RecordingsDest $_.Name
        if (-not (Test-Path $dst)) {
            Copy-Item -Path $_.FullName -Destination $dst
            $copied++
        }
    }
    Write-Host "Migrated $copied measurement file(s) to $RecordingsDest"
}

# Create Start Menu and Desktop shortcuts
$WshShell = New-Object -ComObject WScript.Shell
$StartMenuDir = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
$DesktopDir = [Environment]::GetFolderPath("Desktop")

$Shortcuts = @(
    (Join-Path $StartMenuDir "Silent Room EQ.lnk"),
    (Join-Path $DesktopDir "Silent Room EQ.lnk")
)

foreach ($lnkPath in $Shortcuts) {
    $sc = $WshShell.CreateShortcut($lnkPath)
    $sc.TargetPath = $ExeDest
    $sc.WorkingDirectory = $InstallDir
    $sc.Description = "Silent Room EQ — Raumakustik-Messung & Equalizer APO"
    if (Test-Path $IconDest) {
        $sc.IconLocation = "$IconDest,0"
    } else {
        $sc.IconLocation = "$ExeDest,0"
    }
    $sc.Save()
    Write-Host "Created shortcut: $lnkPath"
}

# Register in Windows Add/Remove Programs (HKCU — no admin required)
$UninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\SilentRoomEQ"
New-Item -Path $UninstallKey -Force | Out-Null
$ExeSizeKB = [int][Math]::Ceiling((Get-Item $ExeDest).Length / 1024)
Set-ItemProperty -Path $UninstallKey -Name "DisplayName" -Value "Silent Room EQ"
Set-ItemProperty -Path $UninstallKey -Name "DisplayVersion" -Value "0.1.0"
Set-ItemProperty -Path $UninstallKey -Name "Publisher" -Value "SilentDot"
Set-ItemProperty -Path $UninstallKey -Name "InstallLocation" -Value $InstallDir
Set-ItemProperty -Path $UninstallKey -Name "DisplayIcon" -Value "$ExeDest,0"
Set-ItemProperty -Path $UninstallKey -Name "EstimatedSize" -Value $ExeSizeKB -Type DWord
Set-ItemProperty -Path $UninstallKey -Name "NoModify" -Value 1 -Type DWord
Set-ItemProperty -Path $UninstallKey -Name "NoRepair" -Value 1 -Type DWord
$UninstallCmd = "powershell -NoProfile -ExecutionPolicy Bypass -Command `"Remove-Item -Recurse -Force '$InstallDir'; Remove-Item -Force '$($Shortcuts[0])','$($Shortcuts[1])' -ErrorAction SilentlyContinue; Remove-Item -Path '$UninstallKey' -Force -ErrorAction SilentlyContinue`""
Set-ItemProperty -Path $UninstallKey -Name "UninstallString" -Value $UninstallCmd

Write-Host ""
Write-Host "Silent Room EQ installed successfully to: $InstallDir"

if ($Launch) {
    Start-Process -FilePath $ExeDest -WorkingDirectory $InstallDir
    Write-Host "Launched Silent Room EQ."
}
