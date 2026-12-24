<#
.SYNOPSIS
    一键增量编译并运行 BeBot (debug 版本)。
.EXAMPLE
    .\run-debug.ps1
    .\run-debug.ps1 -Port 3210
    .\run-debug.ps1 -Rebuild
    .\run-debug.ps1 -NoOpen
#>
[CmdletBinding()]
param(
    [switch]$Rebuild,
    [int]$Port = 0,
    [string]$BindHost = '',
    [switch]$NoOpen,
    [switch]$BuildOnly
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8

$RootDir = Split-Path -Parent $MyInvocation.MyCommand.Path
Set-Location $RootDir

function Write-Log {
    param([string]$Message)
    Write-Host "[BeBot] $Message" -ForegroundColor Cyan
}

function Write-WarnLog {
    param([string]$Message)
    Write-Host "[BeBot] $Message" -ForegroundColor Yellow
}

function Assert-Command {
    param([string]$Name)
    if (-not (Get-Command $Name -ErrorAction SilentlyContinue)) {
        throw "未找到命令 '$Name'，请先安装并确保已加入 PATH。"
    }
}

function Import-DotEnv {
    $envFile = Join-Path $RootDir '.env'
    if (-not (Test-Path $envFile)) { return }
    foreach ($rawLine in (Get-Content -Path $envFile -Encoding UTF8)) {
        $line = $rawLine.Trim()
        if ([string]::IsNullOrWhiteSpace($line) -or $line.StartsWith('#')) { continue }
        if ($line -match '^(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)=(.*)$') {
            $key = $Matches[1]
            $val = $Matches[2].Trim()
            if ([string]::IsNullOrEmpty([Environment]::GetEnvironmentVariable($key))) {
                if (($val.StartsWith('"') -and $val.EndsWith('"')) -or ($val.StartsWith("'") -and $val.EndsWith("'"))) {
                    if ($val.Length -ge 2) {
                        $val = $val.Substring(1, $val.Length - 2)
                    }
                }
                [Environment]::SetEnvironmentVariable($key, $val, 'Process')
            }
        }
    }
}

function Get-InputFiles {
    param([string[]]$RelativePaths)
    $collected = New-Object System.Collections.Generic.List[System.IO.FileInfo]
    foreach ($rel in $RelativePaths) {
        $full = Join-Path $RootDir $rel
        if (Test-Path -LiteralPath $full -PathType Container) {
            foreach ($f in (Get-ChildItem -LiteralPath $full -Recurse -File -ErrorAction SilentlyContinue)) {
                $collected.Add($f)
            }
        }
        elseif (Test-Path -LiteralPath $full -PathType Leaf) {
            $collected.Add((Get-Item -LiteralPath $full))
        }
    }
    return $collected
}

function Get-InputsFingerprint {
    param([System.Collections.Generic.List[System.IO.FileInfo]]$Files)
    if ($null -eq $Files -or $Files.Count -eq 0) {
        return 'empty'
    }
    $rootPrefix = $RootDir.TrimEnd('\', '/') + [System.IO.Path]::DirectorySeparatorChar
    $epoch = [datetime]::new(1970, 1, 1, 0, 0, 0, [System.DateTimeKind]::Utc)
    $entries = New-Object System.Collections.Generic.List[string]
    foreach ($f in $Files) {
        $rel = $f.FullName
        if ($rel.StartsWith($rootPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
            $rel = $rel.Substring($rootPrefix.Length)
        }
        $rel = $rel.Replace('\', '/')
        $mtimeSec = [long][Math]::Floor(($f.LastWriteTimeUtc - $epoch).TotalSeconds)
        $entries.Add("$rel $($f.Length) $mtimeSec")
    }
    $entries.Sort([System.StringComparer]::Ordinal)
    $sb = New-Object System.Text.StringBuilder
    foreach ($line in $entries) {
        [void]$sb.Append($line).Append("`n")
    }
    $bytes = [System.Text.Encoding]::UTF8.GetBytes($sb.ToString())
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $hashBytes = $sha.ComputeHash($bytes)
        return ([System.BitConverter]::ToString($hashBytes)).Replace('-', '').ToLowerInvariant()
    }
    finally {
        $sha.Dispose()
    }
}

function Test-AnyFileNewerThan {
    param(
        [string]$TargetPath,
        [System.Collections.Generic.List[System.IO.FileInfo]]$Files
    )
    if (-not (Test-Path -LiteralPath $TargetPath)) { return $true }
    $targetTime = (Get-Item -LiteralPath $TargetPath).LastWriteTimeUtc
    foreach ($f in $Files) {
        if ($f.LastWriteTimeUtc -gt $targetTime) {
            return $true
        }
    }
    return $false
}

function Stop-ExistingBeBot {
    param([string]$BinaryPath)
    if (-not (Test-Path -LiteralPath $BinaryPath)) { return }
    $fullBin = [System.IO.Path]::GetFullPath($BinaryPath)
    $procs = Get-CimInstance Win32_Process -Filter "Name='be_bot.exe'" -ErrorAction SilentlyContinue
    $stopped = $false
    foreach ($p in $procs) {
        if ($p.ExecutablePath -and ([System.IO.Path]::GetFullPath($p.ExecutablePath) -ieq $fullBin)) {
            Write-WarnLog "停止旧的 debug 进程 (PID $($p.ProcessId))..."
            Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue
            $stopped = $true
        }
    }
    if ($stopped) {
        Start-Sleep -Milliseconds 350
    }
}

Import-DotEnv
Assert-Command 'bun'
Assert-Command 'cargo'

$effectiveHost = if (-not [string]::IsNullOrWhiteSpace($BindHost)) {
    $BindHost
} elseif (-not [string]::IsNullOrWhiteSpace($env:BEBOT_HOST)) {
    $env:BEBOT_HOST
} else {
    '127.0.0.1'
}

$effectivePort = if ($Port -gt 0) {
    "$Port"
} elseif (-not [string]::IsNullOrWhiteSpace($env:BEBOT_PORT)) {
    $env:BEBOT_PORT
} else {
    '3000'
}

$env:BEBOT_HOST = $effectiveHost
$env:BEBOT_PORT = $effectivePort

$BinPath = Join-Path $RootDir 'target\debug\be_bot.exe'
$StampDir = Join-Path $RootDir 'target'
if (-not (Test-Path -LiteralPath $StampDir)) {
    New-Item -ItemType Directory -Path $StampDir -Force | Out-Null
}

$WebDepsStamp = Join-Path $StampDir '.bebot-web-deps.stamp'
$WebBuildStamp = Join-Path $StampDir '.bebot-web-build.stamp'
$RustBuildStamp = Join-Path $StampDir '.bebot-rust-build.stamp'

# 1) 前端依赖检测
$webDepsFiles = Get-InputFiles @('web\package.json', 'web\bun.lock', 'web\bun.lockb')
$webDepsFp = Get-InputsFingerprint $webDepsFiles
$nodeModulesPath = Join-Path $RootDir 'web\node_modules'
$needInstall = $false

if (-not (Test-Path -LiteralPath $nodeModulesPath)) {
    $needInstall = $true
} elseif (Test-Path -LiteralPath $WebDepsStamp) {
    $prev = (Get-Content -LiteralPath $WebDepsStamp -Raw).Trim()
    if ($prev -ne $webDepsFp) { $needInstall = $true }
} else {
    if (Test-AnyFileNewerThan -TargetPath $nodeModulesPath -Files $webDepsFiles) {
        $needInstall = $true
    } else {
        Set-Content -LiteralPath $WebDepsStamp -Value $webDepsFp -NoNewline
    }
}

if ($needInstall) {
    Write-Log '前端依赖有变化，正在运行 bun install...'
    Push-Location (Join-Path $RootDir 'web')
    try {
        & bun install
        if ($LASTEXITCODE -ne 0) { throw "bun install 失败 (exit code $LASTEXITCODE)" }
    }
    finally {
        Pop-Location
    }
    Set-Content -LiteralPath $WebDepsStamp -Value $webDepsFp -NoNewline
}

# 2) 前端构建检测
$webSrcFiles = Get-InputFiles @(
    'web\src',
    'web\public',
    'web\index.html',
    'web\package.json',
    'web\vite.config.ts',
    'web\tsconfig.json',
    'web\tsconfig.app.json',
    'web\tsconfig.node.json',
    'web\components.json'
)
$webSrcFp = Get-InputsFingerprint $webSrcFiles
$webIndexPath = Join-Path $RootDir 'web\dist\index.html'
$needWebBuild = $false

if ($Rebuild -or (-not (Test-Path -LiteralPath $webIndexPath))) {
    $needWebBuild = $true
} elseif (Test-Path -LiteralPath $WebBuildStamp) {
    $prev = (Get-Content -LiteralPath $WebBuildStamp -Raw).Trim()
    if ($prev -ne $webSrcFp) { $needWebBuild = $true }
} else {
    if (Test-AnyFileNewerThan -TargetPath $webIndexPath -Files $webSrcFiles) {
        $needWebBuild = $true
    } else {
        Set-Content -LiteralPath $WebBuildStamp -Value $webSrcFp -NoNewline
    }
}

if ($needWebBuild) {
    Write-Log '前端源码有变化，正在构建 web/dist...'
    Push-Location (Join-Path $RootDir 'web')
    try {
        & bun run build
        if ($LASTEXITCODE -ne 0) { throw "前端构建失败 (exit code $LASTEXITCODE)" }
    }
    finally {
        Pop-Location
    }
    Set-Content -LiteralPath $WebBuildStamp -Value $webSrcFp -NoNewline
} else {
    Write-Log '前端无变化，跳过构建。'
}

# 3) Rust debug 编译检测（包含 web\dist，前端重编后务必重新嵌入）
$rustFiles = Get-InputFiles @(
    'src',
    'web\dist',
    'Cargo.toml',
    'Cargo.lock',
    '.cargo\config.toml',
    'build.rs'
)
$rustFp = Get-InputsFingerprint $rustFiles
$needRustBuild = $false

if ($Rebuild -or $needWebBuild -or (-not (Test-Path -LiteralPath $BinPath))) {
    $needRustBuild = $true
} elseif (Test-Path -LiteralPath $RustBuildStamp) {
    $prev = (Get-Content -LiteralPath $RustBuildStamp -Raw).Trim()
    if ($prev -ne $rustFp) { $needRustBuild = $true }
} else {
    if (Test-AnyFileNewerThan -TargetPath $BinPath -Files $rustFiles) {
        $needRustBuild = $true
    } else {
        Set-Content -LiteralPath $RustBuildStamp -Value $rustFp -NoNewline
    }
}

if ($needRustBuild) {
    Stop-ExistingBeBot -BinaryPath $BinPath
    Write-Log 'Rust 源码有变化，正在编译 debug 版本...'
    & cargo build
    if ($LASTEXITCODE -ne 0) { throw "cargo build 失败 (exit code $LASTEXITCODE)" }
    Set-Content -LiteralPath $RustBuildStamp -Value $rustFp -NoNewline
} else {
    Write-Log 'Rust 无变化，跳过编译。'
}

if ($BuildOnly) {
    Write-Log "构建检查完成 (BuildOnly)：$BinPath"
    exit 0
}

# 4) 启动 debug 程序并在就绪后自动打开浏览器
Stop-ExistingBeBot -BinaryPath $BinPath

$displayHost = if ($effectiveHost -eq '0.0.0.0' -or $effectiveHost -eq '::') {
    '127.0.0.1'
} else {
    $effectiveHost
}
$appUrl = "http://${displayHost}:${effectivePort}"

Write-Log "启动 BeBot (debug): $appUrl  (按 Ctrl+C 停止)"

$browserJob = $null
if (-not $NoOpen) {
    $probeUrl = "$appUrl/api/auth/me"
    $browserJob = Start-Job -ScriptBlock {
        param($TargetUrl, $HealthUrl)
        for ($i = 0; $i -lt 60; $i++) {
            try {
                $req = [System.Net.WebRequest]::Create($HealthUrl)
                $req.Timeout = 1000
                $resp = $req.GetResponse()
                $resp.Close()
                Start-Process $TargetUrl
                return
            }
            catch {
                Start-Sleep -Milliseconds 250
            }
        }
    } -ArgumentList $appUrl, $probeUrl
}

try {
    & $BinPath
    $exitCode = $LASTEXITCODE
}
finally {
    if ($null -ne $browserJob) {
        Stop-Job $browserJob -ErrorAction SilentlyContinue | Out-Null
        Remove-Job $browserJob -Force -ErrorAction SilentlyContinue | Out-Null
    }
}

if ($null -ne $exitCode -and $exitCode -ne 0) {
    exit $exitCode
}
