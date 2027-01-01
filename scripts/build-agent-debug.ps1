# Build the optional local driver AFTER the normal release. Never package it in public zips.
param([switch]$SkipBuild)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
$oldSkip = $env:VNAB_SKIP_PLUGINS
$oldPath = $env:PATH
try {
    if (!(Test-Path -LiteralPath 'Release/lib/vnab_gui.dll')) { throw 'Build the desktop Release first.' }
    if (!$SkipBuild) {
        $env:VNAB_SKIP_PLUGINS = '1'
        $env:PATH = "$HOME\.cargo\bin;$env:PATH"
        cargo build --locked --offline -p vnab-gui --release --features agent-debug --bin vnab-agent-debug
        if ($LASTEXITCODE) { throw 'agent-debug build failed' }
    }
    $source = 'target/release/vnab-agent-debug.exe'
    $dest = 'Release/tools/agent-debug/vnab-agent-debug.exe'
    python scripts/test-agent-debug.py $source
    if ($LASTEXITCODE) { throw 'agent-debug smoke test failed' }
    if (Test-Path -LiteralPath $dest) {
        $backup = "target/agent-debug-before-$(Get-Date -Format 'yyyyMMdd-HHmmss-fff').exe"
        Copy-Item -LiteralPath $dest -Destination $backup
    }
    Copy-Item -LiteralPath $source -Destination $dest -Force
    if ((Get-FileHash -LiteralPath $dest).Hash -ne (Get-FileHash -LiteralPath $source).Hash) {
        throw 'agent-debug copy mismatch'
    }
    Get-FileHash -LiteralPath $dest
} finally {
    $env:VNAB_SKIP_PLUGINS = $oldSkip
    $env:PATH = $oldPath
    Pop-Location
}
