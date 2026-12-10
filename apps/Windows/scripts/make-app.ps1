[CmdletBinding()]
param(
    [switch]$SkipTests,
    [switch]$SkipInstall,
    [switch]$SkipLaunch
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

$windowsRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot ".."))
$repositoryRoot = [System.IO.Path]::GetFullPath((Join-Path $windowsRoot "..\.."))
$tauriRoot = Join-Path $windowsRoot "src-tauri"
$cargoTargetRoot = if ($env:CARGO_TARGET_DIR) {
    $env:CARGO_TARGET_DIR
} else {
    Join-Path $repositoryRoot "target"
}
$bundleDirectories = @(
    (Join-Path $cargoTargetRoot "release\bundle\nsis"),
    (Join-Path $tauriRoot "target\release\bundle\nsis")
) | Select-Object -Unique
$installedExecutable = Join-Path $env:LOCALAPPDATA "WinPlate\winplate-desktop.exe"
$legacyElectronExecutable = Join-Path $env:LOCALAPPDATA "Programs\WinPlate\WinPlate.exe"
$legacyBackendExecutable = Join-Path $env:LOCALAPPDATA "Programs\WinPlate\resources\backend\bin\winplate-backend.exe"
$legacyPythonExecutable = Join-Path $env:LOCALAPPDATA "Programs\WinPlate\resources\python\python.exe"
$startMenuShortcut = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\WinPlate.lnk"
$desktopShortcut = Join-Path ([Environment]::GetFolderPath("Desktop")) "WinPlate.lnk"

function Invoke-Npm {
    param([Parameter(ValueFromRemainingArguments = $true)][string[]]$Arguments)
    & npm.cmd @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "npm command failed: npm $($Arguments -join ' ')"
    }
}

function Stop-ExistingWinPlate {
    $normalizedRepositoryRoot = $repositoryRoot.TrimEnd("\")
    $processes = Get-CimInstance Win32_Process | Where-Object {
        $executablePath = [string]$_.ExecutablePath
        $commandLine = [string]$_.CommandLine
        ($executablePath -and $executablePath.Equals($installedExecutable, [StringComparison]::OrdinalIgnoreCase)) -or
        ($executablePath -and $executablePath.Equals($legacyElectronExecutable, [StringComparison]::OrdinalIgnoreCase)) -or
        ($executablePath -and $executablePath.Equals($legacyBackendExecutable, [StringComparison]::OrdinalIgnoreCase)) -or
        ($executablePath -and $executablePath.Equals($legacyPythonExecutable, [StringComparison]::OrdinalIgnoreCase)) -or
        (
            $_.Name -ieq "winplate-desktop.exe" -and
            $executablePath.IndexOf($normalizedRepositoryRoot, [StringComparison]::OrdinalIgnoreCase) -ge 0
        ) -or
        (
            $_.Name -ieq "electron.exe" -and
            $commandLine.IndexOf($normalizedRepositoryRoot, [StringComparison]::OrdinalIgnoreCase) -ge 0
        ) -or
        (
            $_.Name -ieq "python.exe" -and
            $commandLine.IndexOf($normalizedRepositoryRoot, [StringComparison]::OrdinalIgnoreCase) -ge 0 -and
            $commandLine.IndexOf("winplate_local_api", [StringComparison]::OrdinalIgnoreCase) -ge 0
        )
    }
    foreach ($process in $processes) {
        Stop-Process -Id $process.ProcessId -Force -ErrorAction SilentlyContinue
    }
    if ($processes) {
        Start-Sleep -Milliseconds 750
    }
}

Push-Location $repositoryRoot
try {
    if (-not $SkipTests) {
        Invoke-Npm run windows:test
    }
    Push-Location $tauriRoot
    try {
        & cargo tauri build --bundles nsis
        if ($LASTEXITCODE -ne 0) {
            throw "Tauri NSIS build failed with exit code $LASTEXITCODE."
        }
    } finally {
        Pop-Location
    }
} finally {
    Pop-Location
}

$installer = $bundleDirectories |
    Where-Object { Test-Path -LiteralPath $_ -PathType Container } |
    ForEach-Object { Get-ChildItem -LiteralPath $_ -Filter "WinPlate_*_*-setup.exe" -File } |
    Sort-Object LastWriteTimeUtc -Descending |
    Select-Object -First 1
if ($null -eq $installer) {
    throw "The WinPlate NSIS installer was not created below: $($bundleDirectories -join ', ')"
}

if (-not $SkipInstall) {
    Stop-ExistingWinPlate
    $installerProcess = Start-Process -FilePath $installer.FullName -ArgumentList "/S" -PassThru -Wait
    if ($installerProcess.ExitCode -ne 0) {
        throw "The WinPlate installer failed with exit code $($installerProcess.ExitCode)."
    }
    if (-not (Test-Path -LiteralPath $installedExecutable -PathType Leaf)) {
        throw "WinPlate was not installed at the canonical path $installedExecutable"
    }

    if (-not $SkipLaunch) {
        Start-Process -FilePath $installedExecutable | Out-Null
        $apiReady = $false
        $healthSyncReady = $false
        for ($attempt = 0; $attempt -lt 80; $attempt += 1) {
            if (-not $apiReady) {
                try {
                    $health = Invoke-RestMethod -Uri "http://127.0.0.1:8765/api/health" -TimeoutSec 1
                    if ($health.status -eq "ok") {
                        $apiReady = $true
                    }
                } catch {
                }
            }
            if (-not $healthSyncReady) {
                try {
                    $healthSync = Invoke-RestMethod -Uri "http://127.0.0.1:8766/health" -TimeoutSec 1
                    if ($healthSync) {
                        $healthSyncReady = $true
                    }
                } catch {
                }
            }
            if ($apiReady -and $healthSyncReady) {
                break
            }
            Start-Sleep -Milliseconds 250
        }
        if (-not $apiReady) {
            throw "Installed WinPlate launched, but its loopback API on 127.0.0.1:8765 did not become healthy."
        }
        if (-not $healthSyncReady) {
            throw "Installed WinPlate launched, but its Health sync listener on 127.0.0.1:8766 did not become healthy."
        }

        $installedProcesses = Get-CimInstance Win32_Process | Where-Object {
            $executablePath = [string]$_.ExecutablePath
            $executablePath -and $executablePath.Equals($installedExecutable, [StringComparison]::OrdinalIgnoreCase)
        }
        if (-not $installedProcesses) {
            throw "The canonical installed WinPlate process is not running at $installedExecutable."
        }

        $apiConnection = Get-NetTCPConnection -LocalAddress 127.0.0.1 -LocalPort 8765 -State Listen -ErrorAction SilentlyContinue |
            Select-Object -First 1
        $apiProcess = if ($apiConnection) {
            Get-CimInstance Win32_Process -Filter "ProcessId = $($apiConnection.OwningProcess)"
        }
        $apiProcessPath = if ($apiProcess) { [string]$apiProcess.ExecutablePath } else { "" }
        if (-not $apiProcessPath.Equals($installedExecutable, [StringComparison]::OrdinalIgnoreCase)) {
            throw "Expected $installedExecutable to own 127.0.0.1:8765, found '$apiProcessPath'."
        }
    }

    if (-not (Test-Path -LiteralPath $startMenuShortcut -PathType Leaf)) {
        throw "The WinPlate Start menu shortcut was not created at $startMenuShortcut."
    }
    if (-not (Test-Path -LiteralPath $desktopShortcut -PathType Leaf)) {
        throw "The WinPlate desktop shortcut was not created at $desktopShortcut."
    }
}

Write-Host "Built installer: $($installer.FullName)"
if (-not $SkipInstall) {
    Write-Host "Installed application: $installedExecutable"
}
