# vnab 发布构建：交互菜单 / 命令行参数两种用法
#
# 交互（一般通过根目录 build-release.cmd 双击运行）：
#   0 = 退出
#   1 = 增量构建（cargo 只重编改动过的部分，快）
#   2 = 全量构建（删除旧的 Release 与 target，全新编译，慢）
#
# 命令行（CI / 快捷键，非交互）：
#   pwsh -File scripts\build-release.ps1              增量构建
#   pwsh -File scripts\build-release.ps1 zip          增量构建 + 打包 dist\vnab-windows-x64.zip
#   pwsh -File scripts\build-release.ps1 clean        全量构建
#   pwsh -File scripts\build-release.ps1 clean zip    全量构建 + 打包
#
# 注意：本文件必须保存为 UTF-8 **带 BOM**，否则 Windows PowerShell 5.1 会按 ANSI 解析中文而报语法错。

param(
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$Rest = @()
)

$ErrorActionPreference = 'Stop'

# 让中文在 cmd / Windows Terminal 里都正常显示
try {
    [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
    $OutputEncoding = [System.Text.UTF8Encoding]::new($false)
} catch { }

$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$releaseDir = Join-Path $root 'Release'
$distDir = Join-Path $root 'dist'
$zipName = 'vnab-windows-x64.zip'
$collectPath = Join-Path $root 'scripts\collect-dist.ps1'

# ============================================================
# 1. Rust 工具链（rustup，走 rsproxy 镜像）
# ============================================================
function Initialize-RustTools {
    if (-not $env:RUSTUP_HOME) { $env:RUSTUP_HOME = Join-Path $env:USERPROFILE '.rustup' }
    if (-not $env:CARGO_HOME) { $env:CARGO_HOME = Join-Path $env:USERPROFILE '.cargo' }
    $env:PATH = "$(Join-Path $env:CARGO_HOME 'bin');$env:PATH"
    $env:RUSTUP_DIST_SERVER = 'https://rsproxy.cn'
    $env:RUSTUP_UPDATE_ROOT = 'https://rsproxy.cn/rustup'

    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        throw '找不到 cargo，请先装 rustup（https://rsproxy.cn）'
    }

    # rust-toolchain.toml 指定的通道，缺了就从镜像装
    $toolchainFile = Join-Path $root 'rust-toolchain.toml'
    if (Test-Path $toolchainFile) {
        $channel = (Select-String -Path $toolchainFile -Pattern '^\s*channel\s*=\s*"([^"]+)"' |
            Select-Object -First 1).Matches[0].Groups[1].Value
        if ($channel) {
            $installed = (& rustup toolchain list) -join "`n"
            if ($installed -notmatch [regex]::Escape($channel)) {
                Write-Host "[rustup] 安装工具链 $channel（rsproxy 镜像）..."
                & rustup toolchain install $channel --profile minimal --component rustfmt --component clippy
                if ($LASTEXITCODE -ne 0) { throw "工具链 $channel 安装失败" }
            }
        }
    }
}

# ============================================================
# 2. MSVC + Windows SDK（link.exe / fxc.exe）
# ============================================================
function Get-VsDevShell {
    $candidates = @(
        (Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'),
        (Join-Path $env:ProgramFiles 'Microsoft Visual Studio\Installer\vswhere.exe')
    ) | Where-Object { $_ -and (Test-Path $_) }

    foreach ($vswhere in $candidates) {
        $path = & $vswhere -latest -products * `
            -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath 2>$null
        if ($path) {
            $bat = Join-Path $path.Trim() 'Common7\Tools\VsDevCmd.bat'
            if (Test-Path $bat) { return $bat }
        }
    }
    foreach ($bat in @(
            'D:\Program\VSStudioCode\Community\Common7\Tools\VsDevCmd.bat',
            (Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\2022\Community\Common7\Tools\VsDevCmd.bat')
        )) {
        if ($bat -and (Test-Path $bat)) { return $bat }
    }
    return $null
}

function Initialize-MsvcEnv {
    $devShell = Get-VsDevShell
    if (-not $devShell) { throw '找不到 VsDevCmd.bat（需要 MSVC 生成工具 + Windows SDK）' }

    $envDump = cmd /c "`"$devShell`" -arch=x64 -host_arch=x64 -no_logo >nul 2>&1 && set"
    foreach ($line in $envDump) {
        if ($line -match '^([^=]+)=(.*)$') {
            $k = $Matches[1]
            $v = $Matches[2]
            if ($k -ieq 'Path') { $env:PATH = "$v;$env:PATH" } else { Set-Item -Path "env:$k" -Value $v }
        }
    }
    if (-not (Get-Command link.exe -ErrorAction SilentlyContinue)) { throw 'MSVC link.exe 未就绪' }
    Write-Host "[env] $devShell"
}

# ============================================================
# 3. 采集产物到 Release\
# ============================================================
# 调用仓储自带的 scripts\collect-dist.ps1（按 cargo 产物摆成 vnab.exe + lib\ + plugin\）。
# 必须用 -File 方式跑真实文件，脚本里的 $PSScriptRoot 才是 scripts\ 目录；
# 用 [scriptblock]::Create 读字符串执行会丢掉 $PSScriptRoot，脚本内部 path 全空。
# 它本身是 UTF-8 无 BOM：pwsh 7 直接读没问题；只有 Windows PowerShell 5.1 会当 ANSI 解析，
# 那种情况临时复制一份带 BOM 的同目录副本去跑，跑完删掉。
function Invoke-Collect {
    param([switch]$Zip)

    $argList = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $collectPath,
        '-Profile', 'release', '-Dist', $releaseDir)
    if ($Zip) { $argList += @('-ZipName', $zipName) }

    $pwshCmd = Get-Command pwsh -ErrorAction SilentlyContinue
    if ($pwshCmd) {
        & $pwshCmd.Source @argList | Out-Host
        return $LASTEXITCODE
    }

    $tmp = Join-Path $PSScriptRoot ('.vnab-collect-' + [guid]::NewGuid().ToString('N') + '.ps1')
    $text = [System.IO.File]::ReadAllText($collectPath, [System.Text.Encoding]::UTF8)
    [System.IO.File]::WriteAllText($tmp, $text, [System.Text.UTF8Encoding]::new($true))
    try {
        $tmpArgs = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $tmp,
            '-Profile', 'release', '-Dist', $releaseDir)
        if ($Zip) { $tmpArgs += @('-ZipName', $zipName) }
        & powershell @tmpArgs | Out-Host
        return $LASTEXITCODE
    } finally {
        Remove-Item $tmp -Force -ErrorAction SilentlyContinue
    }
}

# ============================================================
# 4. 一次完整构建
# ============================================================
function Invoke-BuildStep {
    param([switch]$Clean, [switch]$Zip)

    if ($Clean) {
        Write-Host ''
        Write-Host '[clean] 全量构建：删除旧的 Release\ 与 target\'
        if (Test-Path $releaseDir) {
            Remove-Item $releaseDir -Recurse -Force
            Write-Host '[clean] 已删除 Release\'
        }
        if ($Zip) {
            $oldZip = Join-Path $distDir $zipName
            if (Test-Path $oldZip) { Remove-Item $oldZip -Force }
        }
        # 先让 cargo 自己清（处理锁与元数据），再把整个 target\ 抹干净
        $cleanOut = & cargo clean 2>&1
        if ($cleanOut) { Write-Host ($cleanOut -join [Environment]::NewLine) }
        $targetDir = Join-Path $root 'target'
        if (Test-Path $targetDir) {
            Remove-Item $targetDir -Recurse -Force -ErrorAction SilentlyContinue
        }
        Write-Host '[clean] target\ 已清空'
    }

    # VNAB_SKIP_PLUGINS=1：一次 cargo build --workspace 编完所有 cdylib，
    # 免掉 vnab-plugins/build.rs 里那轮二次 cargo 构建，快近一半。
    $env:VNAB_SKIP_PLUGINS = '1'
    $env:CARGO_TERM_COLOR = if ([Console]::IsOutputRedirected) { 'never' } else { 'always' }

    Write-Host ''
    Write-Host "[build] $(Get-Date -Format 'HH:mm:ss')  cargo build --release --workspace"
    & cargo build --release --locked --workspace | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "编译失败（cargo exit=$LASTEXITCODE）" }

    Write-Host '[dist] 收集产物到 Release\'

    # 正在跑的 vnab.exe 会占住 Release\vnab.exe，先结束再覆盖
    $running = Get-Process -Name 'vnab' -ErrorAction SilentlyContinue
    if ($running) {
        Write-Host '[dist] 检测到 vnab.exe 在运行，先结束它再覆盖产物'
        $running | Stop-Process -Force -ErrorAction SilentlyContinue
        Start-Sleep -Seconds 2
    }

    if ($Zip -and -not (Test-Path $distDir)) {
        New-Item -ItemType Directory -Force $distDir | Out-Null
    }

    $attempt = 0
    while ($true) {
        $attempt++
        $code = Invoke-Collect -Zip:$Zip
        if ($code -eq 0) { break }
        if ($attempt -ge 3) { throw "收集失败（产物被占用，collect-dist.ps1 返回 $code）" }
        Write-Host "[dist] 产物被占用，第 $attempt 次失败，2 秒后重试..."
        Start-Sleep -Seconds 2
    }

    Write-Host ''
    Write-Host "[完成] 产物目录：$releaseDir" -ForegroundColor Green
    if ($Zip) {
        $zipPath = Join-Path $distDir $zipName
        if (Test-Path $zipPath) {
            Write-Host "[完成] 压缩包：$zipPath（$([math]::Round((Get-Item $zipPath).Length / 1MB, 1)) MB）" -ForegroundColor Green
        }
    }
}

# ============================================================
# 入口
# ============================================================
try {
    Initialize-RustTools
    Initialize-MsvcEnv
} catch {
    Write-Host ''
    Write-Host "[失败] $($_.Exception.Message)" -ForegroundColor Red
    exit 1
}

# 解析命令行参数；完全没有参数时进交互菜单
$wantClean = $false
$wantZip = $false
$hasArgs = $false
foreach ($a in $Rest) {
    $token = $a.Trim().TrimStart('-', '/')
    if (-not $token) { continue }
    $hasArgs = $true
    switch -Regex ($token) {
        '^(?i)clean$' { $wantClean = $true }
        '^(?i)zip$' { $wantZip = $true }
        default { Write-Host "[warn] 忽略未知参数：$a" -ForegroundColor Yellow }
    }
}

if ($hasArgs) {
    try {
        Invoke-BuildStep -Clean:$wantClean -Zip:$wantZip
    } catch {
        Write-Host ''
        Write-Host "[失败] $($_.Exception.Message)" -ForegroundColor Red
        exit 1
    }
    exit 0
}

# ---------- 交互菜单 ----------
while ($true) {
    Write-Host ''
    Write-Host '======================== vnab 构建 ========================' -ForegroundColor Cyan
    Write-Host '  [0] 退出'
    Write-Host '  [1] 增量构建（只重编改动过的部分，快）'
    Write-Host '  [2] 全量构建（删除旧的 Release 与 target，全新编译，慢）'
    Write-Host '==========================================================' -ForegroundColor Cyan

    $choice = Read-Host '请输入数字 (0/1/2)'
    if ($null -eq $choice) { Write-Host '输入已结束，退出。'; break }

    switch ($choice.Trim()) {
        '0' {
            Write-Host '已退出。'
            return
        }
        '1' {
            try { Invoke-BuildStep }
            catch { Write-Host "`n[失败] $($_.Exception.Message)" -ForegroundColor Red }
            Read-Host '按 Enter 返回菜单' | Out-Null
        }
        '2' {
            try { Invoke-BuildStep -Clean }
            catch { Write-Host "`n[失败] $($_.Exception.Message)" -ForegroundColor Red }
            Read-Host '按 Enter 返回菜单' | Out-Null
        }
        default {
            Write-Host '无效输入，请输入 0、1 或 2。' -ForegroundColor Yellow
        }
    }
}

exit 0
