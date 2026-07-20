[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidateSet("protocol", "hooks-cli")]
    [string]$Workspace
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$workspaceRoot = Join-Path (Resolve-Path (Join-Path $PSScriptRoot "..")) ("packages\{0}\src" -f $Workspace)
$testFiles = @(Get-ChildItem -LiteralPath $workspaceRoot -Recurse -File -Filter "*.test.ts" | Sort-Object FullName)
if ($testFiles.Count -eq 0) {
    throw "No TypeScript tests found under $workspaceRoot"
}

& tsx --test @($testFiles.FullName)
exit $LASTEXITCODE
