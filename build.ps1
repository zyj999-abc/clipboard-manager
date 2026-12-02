# PowerShell 构建脚本：编译 Release 版本并输出到项目根目录
$ErrorActionPreference = "Stop"

Write-Host "Building clipboard-manager (release)..." -ForegroundColor Cyan
cargo build --release

$exe = Join-Path $PSScriptRoot "target\release\clipboard-manager.exe"
if (Test-Path $exe) {
    Copy-Item $exe (Join-Path $PSScriptRoot "clipboard-manager.exe") -Force
    Write-Host "Done: clipboard-manager.exe" -ForegroundColor Green
} else {
    Write-Error "Build failed: $exe not found"
}
