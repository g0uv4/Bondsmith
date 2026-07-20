[CmdletBinding()]
param(
    [ValidateSet("debug", "release")]
    [string]$Profile = "release"
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$triple = (& rustc -vV | Select-String "^host:").ToString().Split(":", 2)[1].Trim()
$source = Join-Path $repoRoot ("target\{0}\bondsmiths-hooks.exe" -f $Profile)
$destination = Join-Path $repoRoot ("apps\tauri\src-tauri\bondsmiths-hooks-{0}.exe" -f $triple)

function Get-Sha256([string]$Path) {
    $sha256 = [System.Security.Cryptography.SHA256]::Create()
    try {
        return [BitConverter]::ToString(
            $sha256.ComputeHash([System.IO.File]::ReadAllBytes($Path))
        ).Replace("-", "")
    }
    finally {
        $sha256.Dispose()
    }
}

if (-not (Test-Path -LiteralPath $source)) {
    throw "Hooks build did not produce $source"
}

$destinationDir = Split-Path -Parent $destination
New-Item -ItemType Directory -Path $destinationDir -Force | Out-Null
$temporary = "$destination.tmp-$([Guid]::NewGuid().ToString('N'))"
try {
    Copy-Item -LiteralPath $source -Destination $temporary -Force
    $sourceHash = Get-Sha256 $source
    $temporaryHash = Get-Sha256 $temporary
    if ($sourceHash -ne $temporaryHash) {
        throw "Sidecar staging hash mismatch: source=$sourceHash temporary=$temporaryHash"
    }
    if (Test-Path -LiteralPath $destination) {
        Remove-Item -LiteralPath $destination -Force
    }
    Move-Item -LiteralPath $temporary -Destination $destination -Force
    $destinationHash = Get-Sha256 $destination
    if ($sourceHash -ne $destinationHash) {
        throw "Sidecar destination hash mismatch: source=$sourceHash destination=$destinationHash"
    }
    Write-Host "Prepared sidecar $destination SHA-256=$destinationHash"
}
finally {
    if (Test-Path -LiteralPath $temporary) {
        Remove-Item -LiteralPath $temporary -Force
    }
}
