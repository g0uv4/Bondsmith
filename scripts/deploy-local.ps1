[CmdletBinding()]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$installDir = Join-Path $env:LOCALAPPDATA "Bondsmiths"
$installExe = Join-Path $installDir "bondsmiths-tauri.exe"
$hookSource = Join-Path $repoRoot "target\release\bondsmiths-hooks.exe"
$localHook = Join-Path $installDir "bondsmiths-hooks.exe"
$runtimeDir = Join-Path $env:APPDATA "Bondsmiths\bin"
$runtimeHook = Join-Path $runtimeDir "bondsmiths-hooks.exe"
$backupBase = Join-Path $env:APPDATA "Bondsmiths\backups"
$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"

function Assert-NoBondsmithsHooks {
    $processes = @(Get-Process -Name "bondsmiths-hooks" -ErrorAction SilentlyContinue)
    if ($processes.Count -eq 0) { return }

    $processIds = ($processes | ForEach-Object { $_.Id }) -join ", "
    throw "bondsmiths-hooks is active (PID: $processIds). Resolve the pending agent permission and retry. Deployment was not started, and the hook process was not stopped."
}

function Assert-HookHashes {
    param([string]$Stage)

    foreach ($path in @($hookSource, $localHook, $runtimeHook)) {
        if (-not (Test-Path -LiteralPath $path)) {
            throw "$Stage hook verification failed because $path does not exist"
        }
    }

    $sourceHash = (Get-FileHash -LiteralPath $hookSource -Algorithm SHA256).Hash
    $localHash = (Get-FileHash -LiteralPath $localHook -Algorithm SHA256).Hash
    $runtimeHash = (Get-FileHash -LiteralPath $runtimeHook -Algorithm SHA256).Hash
    if ($sourceHash -ne $localHash -or $sourceHash -ne $runtimeHash) {
        throw "$Stage hook SHA-256 mismatch: source=$sourceHash local=$localHash roaming=$runtimeHash"
    }
    Write-Host "$Stage hook SHA-256=$sourceHash"
}

function Assert-AppHash {
    param(
        [string]$BuiltExe,
        [string]$Stage
    )

    foreach ($path in @($BuiltExe, $installExe)) {
        if (-not (Test-Path -LiteralPath $path)) {
            throw "$Stage app verification failed because $path does not exist"
        }
    }

    $builtHash = (Get-FileHash -LiteralPath $BuiltExe -Algorithm SHA256).Hash
    $installedHash = (Get-FileHash -LiteralPath $installExe -Algorithm SHA256).Hash
    if ($builtHash -ne $installedHash) {
        throw "$Stage app SHA-256 mismatch: built=$builtHash installed=$installedHash"
    }
    Write-Host "$Stage app SHA-256=$builtHash"
}

function Copy-VerifiedAtomic {
    param(
        [string]$Source,
        [string]$Destination
    )

    if (-not (Test-Path -LiteralPath $Source)) {
        throw "Atomic copy source does not exist: $Source"
    }
    $destinationDir = Split-Path -Parent $Destination
    New-Item -ItemType Directory -Path $destinationDir -Force | Out-Null
    $temporary = "$Destination.tmp-$([Guid]::NewGuid().ToString('N'))"
    try {
        Copy-Item -LiteralPath $Source -Destination $temporary -Force
        $sourceHash = (Get-FileHash -LiteralPath $Source -Algorithm SHA256).Hash
        $temporaryHash = (Get-FileHash -LiteralPath $temporary -Algorithm SHA256).Hash
        if ($sourceHash -ne $temporaryHash) {
            throw "Temporary copy hash mismatch: source=$sourceHash temporary=$temporaryHash"
        }
        if (Test-Path -LiteralPath $Destination) {
            Remove-Item -LiteralPath $Destination -Force
        }
        Move-Item -LiteralPath $temporary -Destination $Destination -Force
        $destinationHash = (Get-FileHash -LiteralPath $Destination -Algorithm SHA256).Hash
        if ($sourceHash -ne $destinationHash) {
            throw "Destination hash mismatch: source=$sourceHash destination=$destinationHash"
        }
    }
    finally {
        if (Test-Path -LiteralPath $temporary) {
            Remove-Item -LiteralPath $temporary -Force
        }
    }
}

function New-DeploymentBackupManifest {
    $stamp = Get-Date -Format "yyyyMMdd-HHmmss"
    $root = Join-Path $backupBase ("deploy-" + $stamp)
    New-Item -ItemType Directory -Path $root -Force | Out-Null
    $targets = @(
        $installExe,
        $localHook,
        $runtimeHook,
        (Join-Path $env:USERPROFILE ".claude\settings.json"),
        (Join-Path $env:USERPROFILE ".grok\hooks\bondsmiths.json"),
        (Join-Path $env:USERPROFILE ".codex\bondsmiths-notify.json")
    )
    $records = foreach ($target in $targets) {
        $exists = Test-Path -LiteralPath $target
        $backup = $null
        $size = $null
        $hash = $null
        if ($exists) {
            $item = Get-Item -LiteralPath $target
            $size = $item.Length
            $hash = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash
            $safe = ($target -replace '[^A-Za-z0-9_.-]', '_').Trim('_')
            $backup = Join-Path $root $safe
            Copy-Item -LiteralPath $target -Destination $backup -Force
            $backupHash = (Get-FileHash -LiteralPath $backup -Algorithm SHA256).Hash
            if ($hash -ne $backupHash) {
                throw "Backup hash mismatch for $target"
            }
        }
        [pscustomobject]@{ Path=$target; Exists=$exists; Size=$size; SHA256=$hash; Backup=$backup }
    }
    $manifest = Join-Path $root "manifest.json"
    $records | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $manifest -Encoding utf8
    Write-Host "Deployment backup manifest=$manifest"
    $manifest
}

function Install-HooksBinary {
    if (-not (Test-Path -LiteralPath $hookSource)) {
        throw "Hooks build did not produce $hookSource"
    }

    # A hook may be blocked waiting for a decision. Never force-stop it or
    # replace its executable while it is active.
    Assert-NoBondsmithsHooks
    New-Item -ItemType Directory -Path $installDir -Force | Out-Null
    New-Item -ItemType Directory -Path $runtimeDir -Force | Out-Null
    try {
        Copy-VerifiedAtomic -Source $hookSource -Destination $localHook
        Copy-VerifiedAtomic -Source $hookSource -Destination $runtimeHook
    }
    catch {
        throw "Failed to install bondsmiths-hooks without stopping an active hook: $($_.Exception.Message)"
    }
    Assert-HookHashes "post-copy"
}

function Stop-BondsmithsProcesses {
    $processes = Get-Process -ErrorAction SilentlyContinue |
        Where-Object { $_.ProcessName -in @("bondsmiths-tauri", "Bondsmiths") }
    foreach ($process in $processes) {
        Stop-Process -Id $process.Id -Force
    }
}

function Wait-BondsmithsStopped {
    for ($attempt = 0; $attempt -lt 40; $attempt++) {
        $running = Get-Process -ErrorAction SilentlyContinue |
            Where-Object { $_.ProcessName -in @("bondsmiths-tauri", "Bondsmiths") }
        if (-not $running) { return }
        Start-Sleep -Milliseconds 250
    }
    throw "Bondsmiths process did not stop before relaunch"
}

function Test-Launch {
    param([string]$Tag)

    # Do not cut the bridge out from under a permission that arrived during
    # build or the previous launch check.
    Assert-NoBondsmithsHooks
    Stop-BondsmithsProcesses
    Wait-BondsmithsStopped
    $process = Start-Process -FilePath $installExe -PassThru
    $current = $null
    for ($attempt = 0; $attempt -lt 40; $attempt++) {
        Start-Sleep -Milliseconds 250
        $current = Get-Process -Id $process.Id -ErrorAction SilentlyContinue
        if ($current -and $current.Responding -and ($current.MainWindowTitle -match "Bondsmiths")) {
            break
        }
    }
    $ok = $current -and $current.Responding -and ($current.MainWindowTitle -match "Bondsmiths")
    $responding = if ($current) { $current.Responding } else { $false }
    $title = if ($current) { $current.MainWindowTitle } else { "<exited>" }
    Write-Host "$Tag Responding=$responding Title=$title OK=$ok"
    if (-not $ok) {
        if ($current) { Stop-Process -Id $current.Id -Force }
        throw "$Tag launch acceptance failed"
    }
}

Push-Location $repoRoot
try {
    if (-not (Get-Command npm.cmd -ErrorAction SilentlyContinue)) {
        throw "npm.cmd was not found on PATH"
    }
    if (-not (Get-Command cargo.exe -ErrorAction SilentlyContinue)) {
        throw "cargo.exe was not found on PATH"
    }

    # Check before stopping the app or building/copying any artifact.
    Assert-NoBondsmithsHooks
    $deploymentManifest = New-DeploymentBackupManifest
    Stop-BondsmithsProcesses
    Wait-BondsmithsStopped
    & npm.cmd run build:hooks
    if ($LASTEXITCODE -ne 0) { throw "hooks build failed with exit code $LASTEXITCODE" }
    & npm.cmd run prepare:sidecar
    if ($LASTEXITCODE -ne 0) { throw "sidecar preparation failed with exit code $LASTEXITCODE" }

    # Use Tauri CLI so beforeBuildCommand runs and frontendDist is embedded.
    & npm.cmd run tauri -w bondsmiths-tauri -- build --debug --no-bundle
    if ($LASTEXITCODE -ne 0) { throw "Tauri build failed with exit code $LASTEXITCODE" }

    $builtExe = Join-Path $repoRoot "target\debug\bondsmiths-tauri.exe"
    if (-not (Test-Path -LiteralPath $builtExe)) {
        throw "Tauri build did not produce $builtExe"
    }
    Install-HooksBinary
    New-Item -ItemType Directory -Path $installDir -Force | Out-Null
    Copy-VerifiedAtomic -Source $builtExe -Destination $installExe
    Assert-AppHash -BuiltExe $builtExe -Stage "post-copy"

    $devListener = Get-NetTCPConnection -State Listen -LocalPort 1420 -ErrorAction SilentlyContinue
    if ($devListener) {
        throw "Port 1420 is listening; refusing to treat a dev-server-backed launch as valid"
    }

    Test-Launch "launch1"
    Test-Launch "launch2"
    Assert-AppHash -BuiltExe $builtExe -Stage "post-launch"
    Assert-HookHashes "post-launch"
    Write-Host "PASS dual launch; leave the second process running for visual Computer Use verification."
}
finally {
    Pop-Location
}
