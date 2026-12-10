<#
.SYNOPSIS
    定期清理 Rust 项目的过期构建产物，防止 target/ 无限膨胀。

.DESCRIPTION
    包装 cargo sweep --time <Days> --recursive：
      - 只删除超过指定天数未修改的产物，保留近期增量编译结果；
      - 递归扫描根目录下所有 Cargo 项目（含 workspace 成员）；
      - 默认跳过以点开头的隐藏目录（.git / .aw 等），不碰 agent-workspace 内部状态。

    根目录解析顺序：
      1. -Roots 参数
      2. 环境变量 RUST_SWEEP_ROOTS（分号分隔）
      3. scripts/rust-sweep.local.json 的 roots 字段（本机配置，不入库）

.EXAMPLE
    pwsh -File scripts/rust-sweep.ps1 -DryRun
    pwsh -File scripts/rust-sweep.ps1 -Days 3
    pwsh -File scripts/rust-sweep.ps1 -Roots 'D:\MyCodes\Rust'
#>
[CmdletBinding()]
param(
    [string[]]$Roots,
    [int]$Days = 7,
    [string]$MaxSize,
    [switch]$DryRun
)

$ErrorActionPreference = 'Stop'

function Resolve-Roots {
    param([string[]]$Explicit)

    if ($Explicit -and $Explicit.Count -gt 0) {
        return $Explicit
    }

    if ($env:RUST_SWEEP_ROOTS) {
        $fromEnv = $env:RUST_SWEEP_ROOTS -split ';' | Where-Object { $_.Trim() }
        if ($fromEnv.Count -gt 0) {
            return $fromEnv
        }
    }

    $localConfig = Join-Path $PSScriptRoot 'rust-sweep.local.json'
    if (Test-Path $localConfig) {
        $cfg = Get-Content $localConfig -Raw | ConvertFrom-Json
        if ($cfg.roots -and $cfg.roots.Count -gt 0) {
            return $cfg.roots
        }
    }

    throw "未指定根目录。用 -Roots、$env:RUST_SWEEP_ROOTS 或 scripts/rust-sweep.local.json 三选一。"
}

function Get-TargetBytes {
    param([string]$Root)

    $total = 0L
    Get-ChildItem -Path $Root -Recurse -Directory -Filter 'target' -Force -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -notmatch '\\\.git\\' -and $_.FullName -notmatch '\\\.[^\\]+\\' } |
        ForEach-Object {
            $size = (Get-ChildItem -LiteralPath $_.FullName -Recurse -File -Force -ErrorAction SilentlyContinue |
                Measure-Object -Property Length -Sum).Sum
            if ($size) { $total += $size }
        }
    return $total
}

$resolvedRoots = Resolve-Roots -Explicit $Roots

foreach ($root in $resolvedRoots) {
    if (-not (Test-Path $root)) {
        Write-Warning "根目录不存在，跳过：$root"
        continue
    }

    $before = Get-TargetBytes -Root $root
    Write-Host ("[{0}] 清理前 target 合计 {1} MB" -f $root, [math]::Round($before / 1MB, 1))

    $args = @('sweep', '--time', $Days, '--recursive')
    if ($MaxSize) { $args += @('--maxsize', $MaxSize) }
    if ($DryRun) { $args += '--dry-run' }
    $args += $root

    & cargo @args
    if ($LASTEXITCODE -ne 0) {
        Write-Warning "cargo sweep 退出码 $LASTEXITCODE，继续处理下一个根目录"
    }

    $after = Get-TargetBytes -Root $root
    Write-Host ("[{0}] 清理后 target 合计 {1} MB，回收 {2} MB" -f $root, [math]::Round($after / 1MB, 1), [math]::Round(($before - $after) / 1MB, 1))
}
