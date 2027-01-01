# 把 cargo 产物按分发布局摆进 dist\vnab-windows-x64\（两个 exe + lib\* + plugin\*）。
#
# 用途：
#   * CI 里配合 VNAB_SKIP_PLUGINS=1 使用：直接 `cargo build --workspace` 一次编完所有 cdylib，
#     省掉 vnab-plugins/build.rs 那轮二次 cargo 构建（本地/云端都能快近一半）。
#   * 本地也能用：
#       $env:VNAB_SKIP_PLUGINS = "1"
#       cargo build --profile fast --locked --workspace
#       pwsh -File scripts\collect-dist.ps1 -Profile fast -ZipName vnab-dev-windows-x64.zip
#
# 用法：
#   pwsh -File scripts\collect-dist.ps1 [-Profile fast|release] [-Dist dist\vnab-windows-x64] [-ZipName name.zip]
param(
    [string]$Profile = 'fast',
    [string]$Dist = 'dist\vnab-windows-x64',
    [string]$ZipName = ''
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$out = Join-Path 'target' $Profile
if (-not (Test-Path $out)) { throw "没有 target\$Profile：先 cargo build --profile $Profile --locked --workspace（记得 VNAB_SKIP_PLUGINS=1）" }

# 引擎 DLL 名单直接按 engines\*\Cargo.toml 推导，新增引擎不用改脚本。
$engines = Get-ChildItem (Join-Path $root 'engines') -Directory |
    Where-Object { Test-Path (Join-Path $_.FullName 'Cargo.toml') } |
    Sort-Object Name |
    ForEach-Object { "vnab_$($_.Name).dll" }

Remove-Item $Dist -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force (Join-Path $Dist 'lib'), (Join-Path $Dist 'plugin'), (Join-Path $Dist 'PSWBook') | Out-Null

$missing = [System.Collections.Generic.List[string]]::new()

function Take([string]$file, [string]$dest) {
    $src = Join-Path $out $file
    if (Test-Path $src) { Copy-Item $src $dest -Force } else { $script:missing.Add($file) }
}

Take 'vnab.exe' $Dist
Take 'vnab-cli.exe' $Dist
foreach ($dll in 'vnab_media.dll', 'vnab_gui.dll') { Take $dll (Join-Path $Dist 'lib') }
foreach ($dll in $engines) { Take $dll (Join-Path $Dist 'plugin') }
foreach ($doc in 'README.md', 'LICENSE', 'THIRD_PARTY_NOTICES.md') { Copy-Item (Join-Path $root $doc) $Dist -Force }
if (Test-Path (Join-Path $root 'AGENT_DEBUG.md')) { Copy-Item (Join-Path $root 'AGENT_DEBUG.md') $Dist -Force }
foreach ($file in 'entries.json', 'README.md') {
    $preset = Join-Path (Join-Path $root 'third_party\PSWBook') $file
    Copy-Item -LiteralPath $preset -Destination (Join-Path $Dist 'PSWBook') -Force
}

if ($missing.Count -gt 0) { throw "产物缺失（target\$Profile）：$($missing -join ', ')" }

$files = Get-ChildItem $Dist -Recurse -File
Write-Host "收集完成：$($files.Count) 个文件，$([math]::Round(($files | Measure-Object Length -Sum).Sum / 1MB, 1)) MB"
$files | ForEach-Object { $_.FullName.Substring($root.Length + 1) } | Sort-Object | Write-Host

if ($ZipName) {
    if (-not $ZipName.EndsWith('.zip')) { $ZipName += '.zip' }
    $zip = Join-Path 'dist' $ZipName
    Remove-Item $zip -Force -ErrorAction SilentlyContinue
    Compress-Archive -Path (Join-Path $Dist '*') -DestinationPath $zip -Force
    Write-Host "压缩包：$zip（$([math]::Round((Get-Item $zip).Length / 1MB, 1)) MB）"
}
