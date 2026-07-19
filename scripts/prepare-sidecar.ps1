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

if (-not (Test-Path -LiteralPath $source)) {
    throw "Hooks build did not produce $source"
}

$destinationDir = Split-Path -Parent $destination
New-Item -ItemType Directory -Path $destinationDir -Force | Out-Null
$temporary = "$destination.tmp-$([Guid]::NewGuid().ToString('N'))"
try {
    Copy-Item -LiteralPath $source -Destination $temporary -Force
    $sourceHash = (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash
    $temporaryHash = (Get-FileHash -LiteralPath $temporary -Algorithm SHA256).Hash
    if ($sourceHash -ne $temporaryHash) {
        throw "Sidecar staging hash mismatch: source=$sourceHash temporary=$temporaryHash"
    }
    if (Test-Path -LiteralPath $destination) {
        Remove-Item -LiteralPath $destination -Force
    }
    Move-Item -LiteralPath $temporary -Destination $destination -Force
    $destinationHash = (Get-FileHash -LiteralPath $destination -Algorithm SHA256).Hash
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
