[CmdletBinding()]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
Push-Location $repoRoot
try {
    $failures = [System.Collections.Generic.List[string]]::new()

    function Invoke-VerifyStep {
        param(
            [string]$Name,
            [scriptblock]$Action
        )
        Write-Host "VERIFY $Name"
        try {
            $global:LASTEXITCODE = 0
            & $Action
            if ($LASTEXITCODE -ne 0) {
                throw "exit code $LASTEXITCODE"
            }
            Write-Host "PASS $Name"
        }
        catch {
            Write-Host "FAIL $Name : $($_.Exception.Message)"
            $failures.Add($Name)
        }
    }

    Invoke-VerifyStep "prepare hooks sidecar" {
        & cargo build -p bondsmiths-hooks --release
        if ($LASTEXITCODE -ne 0) { throw "hooks release build failed with exit code $LASTEXITCODE" }
        & npm.cmd run prepare:sidecar
        if ($LASTEXITCODE -ne 0) { throw "sidecar preparation failed with exit code $LASTEXITCODE" }
    }
    Invoke-VerifyStep "npm typecheck" { & npm.cmd run typecheck }
    Invoke-VerifyStep "npm tests" { & npm.cmd test }
    Invoke-VerifyStep "cargo fmt check" { & cargo fmt --all -- --check }
    Invoke-VerifyStep "workspace tests" { & cargo test --workspace }
    Invoke-VerifyStep "workspace check" { & cargo check --workspace }
    Invoke-VerifyStep "deploy script AST" {
        $tokens = $null
        $errors = $null
        [System.Management.Automation.Language.Parser]::ParseFile(
            (Join-Path $repoRoot "scripts\deploy-local.ps1"),
            [ref]$tokens,
            [ref]$errors
        ) | Out-Null
        if ($errors.Count -gt 0) {
            throw (($errors | ForEach-Object { $_.Message }) -join "; ")
        }
    }
    Invoke-VerifyStep "tauri frontend build" { & npm.cmd run build -w bondsmiths-tauri }

    if ($failures.Count -gt 0) {
        throw ("Verification failed: " + ($failures -join ", "))
    }
    Write-Host "PASS verify"
}
finally {
    Pop-Location
}
