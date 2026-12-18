# GitHub 标准 Windows 运行器专用；不改变本地交互构建设置。
param(
    [Parameter(Mandatory)]
    [ValidateSet('Setup', 'CacheBudget', 'Package')]
    [string]$Task
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if ($env:GITHUB_ACTIONS -ne 'true' -or -not $IsWindows) {
    throw '此脚本仅供 GitHub Actions 的 Windows pwsh 步骤使用。'
}
$root = Split-Path -Parent $PSScriptRoot
Set-Location -LiteralPath $root

switch ($Task) {
    'Setup' {
        $env:CARGO_HOME = Join-Path $env:RUNNER_TEMP 'vnab-cargo'
        New-Item -ItemType Directory -Path $env:CARGO_HOME -Force | Out-Null
        "CARGO_HOME=$env:CARGO_HOME" | Out-File -LiteralPath $env:GITHUB_ENV -Encoding utf8 -Append
        $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
        if (-not (Test-Path -LiteralPath $vswhere)) { throw '未找到 Visual Studio Installer/vswhere.exe。' }
        $vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
        if ($LASTEXITCODE -ne 0 -or -not $vs) { throw '标准 Windows 运行器缺少 MSVC x64 工具。' }
        $devShell = Join-Path ($vs | Select-Object -First 1) 'Common7\Tools\VsDevCmd.bat'
        $dump = & $env:ComSpec /d /c "call `"$devShell`" -arch=x64 -host_arch=x64 -no_logo >nul 2>&1 && set"
        if ($LASTEXITCODE -ne 0) { throw '初始化 MSVC/Windows SDK 失败。' }
        foreach ($line in $dump) {
            if ($line -notmatch '^([^=]+)=(.*)$') { continue }
            $key, $value = $Matches[1], $Matches[2]
            # 只传递工具链变量，不复制运行器令牌等其他环境内容。
            if ($key -match '^(PATH|INCLUDE|LIB|LIBPATH|VC.*|VS.*|Windows.*|UniversalCRTSdkDir|UCRTVersion|ExtensionSdkDir|Framework.*|DevEnvDir)$') {
                Set-Item -LiteralPath "env:$key" -Value $value
                "$key=$value" | Out-File -LiteralPath $env:GITHUB_ENV -Encoding utf8 -Append
            }
        }
        foreach ($tool in 'cl.exe', 'link.exe', 'rc.exe') {
            if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) { throw "未找到 $tool。" }
        }
        $sdkBin = Join-Path $env:WindowsSdkDir 'bin'
        $fxc = Get-ChildItem -LiteralPath $sdkBin -Directory |
            Sort-Object { try { [version]$_.Name } catch { [version]'0.0' } } -Descending |
            ForEach-Object { Join-Path $_.FullName 'x64\fxc.exe' } |
            Where-Object { Test-Path -LiteralPath $_ } |
            Select-Object -First 1
        if (-not $fxc) { throw 'Windows SDK 缺少 fxc.exe，无法编译 GUI 着色器。' }
        "GPUI_FXC_PATH=$fxc" | Out-File -LiteralPath $env:GITHUB_ENV -Encoding utf8 -Append

        # 云端使用 Rust 官方分发源。
        $env:RUSTUP_DIST_SERVER = 'https://static.rust-lang.org'
        $env:RUSTUP_UPDATE_ROOT = 'https://static.rust-lang.org/rustup'
        "RUSTUP_DIST_SERVER=$env:RUSTUP_DIST_SERVER" | Out-File -LiteralPath $env:GITHUB_ENV -Encoding utf8 -Append
        "RUSTUP_UPDATE_ROOT=$env:RUSTUP_UPDATE_ROOT" | Out-File -LiteralPath $env:GITHUB_ENV -Encoding utf8 -Append
        $toolchain = Get-Content -LiteralPath (Join-Path $root 'rust-toolchain.toml') -Raw
        if ($toolchain -notmatch '(?m)^channel\s*=\s*"([^"\r\n]+)"\s*$') { throw 'rust-toolchain.toml 缺少 channel。' }
        $channel = $Matches[1]
        & rustup toolchain install $channel --profile minimal --component rustfmt --component clippy
        if ($LASTEXITCODE -ne 0) { throw '安装 Rust 工具链失败。' }
        & rustc --version
        if ($LASTEXITCODE -ne 0) { throw 'Rust 工具链不可用。' }
        & cargo --version
        if ($LASTEXITCODE -ne 0) { throw 'Cargo 不可用。' }
        Write-Host "MSVC: $devShell"
        Write-Host "FXC: $fxc"
        Get-PSDrive -PSProvider FileSystem | Select-Object Name, @{N='FreeGiB'; E={[math]::Round($_.Free / 1GB, 2)}} | Format-Table
    }
    'CacheBudget' {
        [long]$bytes = 0
        foreach ($relative in 'registry/cache', 'registry/index', 'git/db') {
            $path = Join-Path $env:CARGO_HOME $relative
            if (Test-Path -LiteralPath $path) {
                Get-ChildItem -LiteralPath $path -File -Recurse -Force | ForEach-Object { $bytes += $_.Length }
            }
        }
        $save = $bytes -gt 0 -and $bytes -le 512MB
        "save=$($save.ToString().ToLowerInvariant())" | Out-File -LiteralPath $env:GITHUB_OUTPUT -Encoding utf8 -Append
        $message = '依赖下载缓存：{0:N2} MiB；本次保存：{1}（上限 512 MiB）。' -f ($bytes / 1MB), $save
        Write-Host $message
        $message | Out-File -LiteralPath $env:GITHUB_STEP_SUMMARY -Encoding utf8 -Append
    }
    'Package' {
        $shortSha = $env:GITHUB_SHA.Substring(0, 8)
        $zipName = "vnab-windows-x64-$shortSha.zip"
        # 收集器只复制明确列出的 EXE、运行库、插件和许可证，不上传 target。
        & (Join-Path $PSScriptRoot 'collect-dist.ps1') -Profile release -Dist 'dist/vnab-windows-x64' -ZipName $zipName
        $zip = Get-Item -LiteralPath (Join-Path $root "dist/$zipName")
        if ($zip.Length -gt 200MB) { throw '压缩包超过 200 MiB，本次停止上传；请检查是否误收集大文件。' }
        $hash = (Get-FileHash -LiteralPath $zip.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        @(
            '## Windows x64 构建',
            "提交：$env:GITHUB_SHA",
            ('产物：{0}（{1:N2} MiB），保留 1 天。' -f $zip.Name, ($zip.Length / 1MB)),
            "SHA256: $hash",
            '不包含 PDB 调试符号；完整 GUI 与所有引擎插件均在包内。'
        ) | Out-File -LiteralPath $env:GITHUB_STEP_SUMMARY -Encoding utf8 -Append
    }
}
