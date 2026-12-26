# 啟動 Windows 桌面介面。預設是現代化的 GPUI 版（desktop-gpui/）；
# 加上 -Legacy 改啟動 Win32 原生版（備援，cracamole-desktop）。
#
# 在 PowerShell 中隱藏輸入管理員密碼（至少 12 字元），只設定在啟動程序的環境變數；
# 程式結束後還原原本的值。每次啟動都做增量建置，避免執行到舊版（第一次約數分鐘）。
#
#   .\scripts\run_desktop.ps1            # GPUI 版
#   .\scripts\run_desktop.ps1 -Release
#   .\scripts\run_desktop.ps1 -Legacy    # Win32 版
param(
    [switch]$Release,
    [switch]$Legacy
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if ($Legacy) {
    $name = 'cracamole-desktop-win32'
    $build = @("build", "-p", "cracamole-desktop", "--bin", "cracamole-desktop-win32", "--locked")
} else {
    $name = 'cracamole-desktop-gpui'
    $build = @('build', '--manifest-path', (Join-Path $root 'desktop-gpui\Cargo.toml'), '--locked')
}

if ($Release) { $build += '--release' }
# 執行檔位置以本次建置回報的為準，不假設輸出目錄（使用者可能設定了 target-dir）。
$build += '--message-format=json-render-diagnostics'
# GPUI 的元件樹很深，rustc 預設堆疊可能不足。
$env:RUST_MIN_STACK = '536870912'
# 相依套件的建置腳本會在編譯時執行，建置期間移除既有的管理員密碼。
$inherited = [Environment]::GetEnvironmentVariable('CRACAMOLE_ADMIN_PASSWORD', 'Process')
[Environment]::SetEnvironmentVariable('CRACAMOLE_ADMIN_PASSWORD', $null, 'Process')
Push-Location $root
# cargo 的 JSON 是 UTF-8，避免非 ASCII 路徑被主控台字碼頁解錯。
$encoding = [Console]::OutputEncoding
try {
    [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false
    $messages = & cargo @build
}
finally {
    [Console]::OutputEncoding = $encoding
    Pop-Location
    [Environment]::SetEnvironmentVariable('CRACAMOLE_ADMIN_PASSWORD', $inherited, 'Process')
}
if ($LASTEXITCODE -ne 0) { throw '建置失敗' }
$binary = $messages |
    Where-Object { $_ -like '*"reason":"compiler-artifact"*' } |
    ForEach-Object { $_ | ConvertFrom-Json } |
    Where-Object { $_.target.name -eq $name -and $_.target.kind -contains 'bin' -and $_.executable } |
    ForEach-Object { $_.executable } |
    Select-Object -Last 1
if (-not $binary -or -not (Test-Path -LiteralPath $binary)) { throw "找不到建置出的執行檔：$name" }

$secure = Read-Host '請輸入管理員密碼（至少 12 字元）' -AsSecureString
$previous = [Environment]::GetEnvironmentVariable('CRACAMOLE_ADMIN_PASSWORD', 'Process')
$pointer = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($secure)
try {
    $env:CRACAMOLE_ADMIN_PASSWORD = [Runtime.InteropServices.Marshal]::PtrToStringBSTR($pointer)
    & $binary
}
finally {
    [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($pointer)
    [Environment]::SetEnvironmentVariable('CRACAMOLE_ADMIN_PASSWORD', $previous, 'Process')
}
