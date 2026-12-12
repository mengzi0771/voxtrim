<#
.SYNOPSIS
    VoxTrim 端到端验收「残留自检」脚本（只读观测）。

.DESCRIPTION
    对应 docs/plan.md 端到端验收第 4 项：任务中途取消或直接关闭窗口后，
    确认无残留 ffmpeg / sherpa-onnx 僵尸进程，且 app_cache_dir/jobs/ 已彻底清空。
    另可追加扫描输出目录中的 *.part 未完成下载残留。

    本脚本为**只读**观测：不杀进程、不删文件、不写入被检查目录。

    典型调用（示例，勿直接复制路径）：
        # 默认推导缓存根，不检查 *.part
        pwsh -File scripts/check-e2e-cleanup.ps1

        # 显式指定缓存根并追加输出目录扫描
        pwsh -File scripts/check-e2e-cleanup.ps1 -CacheRoot "%LOCALAPPDATA%\com.voxtrim.desktop\cache" -OutputDir "D:\out","E:\export"

    退出码：0 = 干净；1 = 发现残留；2 = 参数错误。
#>
[CmdletBinding()]
param(
    # app_cache_dir 根路径；留空则按 VoxTrim 的 identifier 自动推导
    [string] $CacheRoot = "",

    # 额外扫描 *.part 残留的输出/目标目录；可传多个，留空则不扫描
    [string[]] $OutputDir = @(),

    # 残留进程名白名单，默认覆盖 FFmpeg 与 sherpa-onnx 全家桶
    [string[]] $ProcessNames = @(
        "ffmpeg", "ffprobe", "sherpa-onnx-offline", "sherpa-onnx-vad"
    )
)

# Tauri v2 在 Windows 上的 app_cache_dir 为 %LOCALAPPDATA%\<identifier>\cache。
# 标识唯一真值来自 src-tauri/tauri.conf.json，此处不再硬编码，避免改标识后自检恒报「干净」。
$RepoRoot = Split-Path -Parent $PSScriptRoot
$ConfPath = Join-Path $RepoRoot "src-tauri\tauri.conf.json"
$AppIdentifier = $null
if (Test-Path -LiteralPath $ConfPath -PathType Leaf) {
    try {
        $AppIdentifier = (Get-Content -LiteralPath $ConfPath -Raw | ConvertFrom-Json).identifier
    } catch {
        Write-Error "无法解析 $ConfPath：$($_.Exception.Message)"
        exit 2
    }
}
if ([string]::IsNullOrWhiteSpace($AppIdentifier)) {
    Write-Error "无法从 $ConfPath 读取 identifier，请用 -CacheRoot 显式指定缓存目录。"
    exit 2
}

# ---------------------------------------------------------------------------
# 参数归一与校验
# ---------------------------------------------------------------------------
if ([string]::IsNullOrWhiteSpace($CacheRoot)) {
    if ([string]::IsNullOrWhiteSpace($env:LOCALAPPDATA)) {
        Write-Error "无法推导缓存目录：环境变量 LOCALAPPDATA 为空，请用 -CacheRoot 显式指定。"
        exit 2
    }
    $CacheRoot = Join-Path $env:LOCALAPPDATA $AppIdentifier
    $CacheRoot = Join-Path $CacheRoot "cache"
}

if (Test-Path -LiteralPath $CacheRoot -PathType Leaf) {
    Write-Error "参数错误：-CacheRoot 指向的是文件而非目录：$CacheRoot"
    exit 2
}

$CacheRoot = [System.IO.Path]::GetFullPath($CacheRoot)
$JobsDir = Join-Path $CacheRoot "jobs"
$ScanDirs = @($OutputDir | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
$ScanNames = @($ProcessNames | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })

$JobsDirExists = Test-Path -LiteralPath $JobsDir -PathType Container

# ---------------------------------------------------------------------------
# 检查范围
# ---------------------------------------------------------------------------
Write-Host "=== 检查范围 ==="
Write-Host "  缓存根目录：$CacheRoot"
Write-Host "  jobs 目录存在：$(if ($JobsDirExists) { '是' } else { '否' })"
if ($ScanNames.Count -gt 0) {
    Write-Host "  进程名白名单：$($ScanNames -join ', ')"
} else {
    Write-Host "  进程名白名单：（空，跳过进程检查）"
}
if ($ScanDirs.Count -gt 0) {
    Write-Host "  输出目录扫描：$($ScanDirs -join ', ')"
} else {
    Write-Host "  （未指定输出目录，跳过 *.part 检查）"
}
Write-Host ""

# ---------------------------------------------------------------------------
# 检查 1 · 残留进程
# ---------------------------------------------------------------------------
Write-Host "=== 检查 1 · 残留进程 ==="
$processHits = @()
foreach ($name in $ScanNames) {
    $found = Get-Process -Name $name -ErrorAction SilentlyContinue
    foreach ($proc in $found) {
        $startText = "—"
        try {
            if ($null -ne $proc.StartTime) {
                $startText = $proc.StartTime.ToString("yyyy-MM-dd HH:mm:ss")
            }
        } catch {
            $startText = "—"
        }

        $pathText = "—"
        try {
            $pathText = $proc.Path
        } catch {
            $pathText = "—"
        }
        if ([string]::IsNullOrWhiteSpace($pathText)) {
            $pathText = "—"
        }

        $processHits += [pscustomobject]@{
            Name  = $proc.ProcessName
            Id    = $proc.Id
            Start = $startText
            Path  = $pathText
        }
    }
}

if ($processHits.Count -gt 0) {
    foreach ($hit in $processHits) {
        Write-Host "  $($hit.Name) ($($hit.Id)) · $($hit.Start) · $($hit.Path)"
    }
} else {
    Write-Host "  无残留进程"
}
Write-Host ""

# ---------------------------------------------------------------------------
# 检查 2 · 作业缓存残留
# ---------------------------------------------------------------------------
Write-Host "=== 检查 2 · 作业缓存 ==="
$jobEntries = @()
if ($JobsDirExists) {
    $jobEntries = @(Get-ChildItem -LiteralPath $JobsDir -Force -ErrorAction SilentlyContinue)
}

if ($jobEntries.Count -gt 0) {
    foreach ($entry in $jobEntries) {
        $kind = if ($entry.PSIsContainer) { "目录" } else { "文件" }
        Write-Host "  $kind $($entry.FullName)"
    }
} else {
    Write-Host "  作业缓存已清空"
}
Write-Host ""

# ---------------------------------------------------------------------------
# 检查 3 · *.part 残留
# ---------------------------------------------------------------------------
Write-Host "=== 检查 3 · *.part 残留 ==="
$partHits = @()
$missingDirs = @()

if ($ScanDirs.Count -eq 0) {
    Write-Host "  已跳过（未指定输出目录）"
} else {
    foreach ($dir in $ScanDirs) {
        if (-not (Test-Path -LiteralPath $dir -PathType Container)) {
            $missingDirs += $dir
            continue
        }
        $found = @(Get-ChildItem -LiteralPath $dir -Filter "*.part" -File -Recurse -Force -ErrorAction SilentlyContinue)
        $partHits += $found
    }

    if ($partHits.Count -gt 0) {
        foreach ($part in $partHits) {
            Write-Host "  $($part.FullName)"
        }
    } else {
        Write-Host "  无 *.part 残留"
    }

    foreach ($dir in $missingDirs) {
        Write-Host "  [警告] 目录不存在：$dir"
    }
}
Write-Host ""

# ---------------------------------------------------------------------------
# 总结与退出码
# ---------------------------------------------------------------------------
$total = $processHits.Count + $jobEntries.Count + $partHits.Count
if ($total -gt 0) {
    Write-Host "结果：发现 $total 项残留（退出码 1）"
    exit 1
}

Write-Host "结果：干净（退出码 0）"
exit 0
