param(
    [switch]$SkipBuild,
    [string]$Version = "",
    [string]$RepoSlug = "DDSSY/flashpin",
    [string]$OutRoot = ""
)

$ErrorActionPreference = "Stop"

$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$repoDir = Split-Path -Parent $scriptDir
$workspaceRoot = Split-Path -Parent $repoDir
if ([string]::IsNullOrWhiteSpace($OutRoot)) {
    $OutRoot = Join-Path $workspaceRoot "dist"
} elseif (-not [System.IO.Path]::IsPathRooted($OutRoot)) {
    $OutRoot = Join-Path $repoDir $OutRoot
}

if ([string]::IsNullOrWhiteSpace($Version)) {
    $cargoToml = Get-Content (Join-Path $repoDir "Cargo.toml") -Raw
    if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        $Version = "1.0.0"
    }
}
$Version = $Version.TrimStart('v', 'V')

$distDir = Join-Path $OutRoot "flashpin"
$distModelsDir = Join-Path $distDir "models"
$artifactsDir = Join-Path $OutRoot "artifacts"
$targetExe = "C:\Users\sunsi\Tools\pixpin-rs-target\release-dist\flashpin.exe"
$fallbackTargetExe = Join-Path $repoDir "target\release-dist\flashpin.exe"

$candidateModelDirs = @(
    (Join-Path $env:LOCALAPPDATA "FlashPin\models"),
    (Join-Path $env:LOCALAPPDATA "pixpin-rs\models")
)
$srcModelsDir = $candidateModelDirs | Where-Object { Test-Path (Join-Path $_ "onnxruntime.dll") } | Select-Object -First 1
if (-not $srcModelsDir) {
    $srcModelsDir = $candidateModelDirs[0]
}

if (-not $SkipBuild) {
    $env:PATH = "C:\Users\sunsi\.cargo\bin;$env:PATH;C:\Users\sunsi\Tools\mingw64\bin"
    Push-Location $repoDir
    try {
        Write-Host "[1/5] Building 闪贴 (FlashPin) v$Version (release-dist)..."
        $buildOk = $false
        for ($attempt = 1; $attempt -le 12; $attempt++) {
            cargo build --profile release-dist -p app -j 1
            if ($LASTEXITCODE -eq 0) {
                $buildOk = $true
                break
            }
            Write-Host "[retry $attempt/12] cargo build exited $LASTEXITCODE; resuming from cache..."
            Start-Sleep -Seconds 1
        }
        if (-not $buildOk) {
            throw "cargo build --profile release-dist failed after 12 attempts (last exit code $LASTEXITCODE)"
        }
    } finally {
        Pop-Location
    }
}

if (-not (Test-Path $targetExe) -and (Test-Path $fallbackTargetExe)) {
    $targetExe = $fallbackTargetExe
}
if (-not (Test-Path $targetExe)) {
    throw "Release binary not found at $targetExe"
}

Write-Host "[2/5] Assembling portable Release bundle at $distDir ..."
if (Test-Path $distDir) {
    Remove-Item -Path $distDir -Recurse -Force
}
New-Item -ItemType Directory -Path $distModelsDir -Force | Out-Null
New-Item -ItemType Directory -Path $artifactsDir -Force | Out-Null

Copy-Item -Path $targetExe -Destination (Join-Path $distDir "flashpin.exe") -Force

$modelFiles = @(
    "onnxruntime.dll",
    "onnxruntime_providers_shared.dll",
    "PP-OCRv6_det_small.onnx",
    "PP-OCRv6_rec_small.onnx"
)
foreach ($f in $modelFiles) {
    $src = Join-Path $srcModelsDir $f
    if (-not (Test-Path $src)) {
        throw "Required OCR asset missing: $src (run setup-paddle-ocr.ps1 first)"
    }
    Copy-Item -Path $src -Destination (Join-Path $distModelsDir $f) -Force
}
$dmlDll = Join-Path $srcModelsDir "DirectML.dll"
if (Test-Path $dmlDll) {
    Copy-Item -Path $dmlDll -Destination (Join-Path $distModelsDir "DirectML.dll") -Force
}

$utf8Bom = [System.Text.UTF8Encoding]::new($true)
$utf8NoBom = [System.Text.UTF8Encoding]::new($false)

Write-Host "[3/5] Writing install.ps1, uninstall.ps1, and README.txt..."

$installScript = @'
param(
    [switch]$AutoStart
)

$ErrorActionPreference = "Stop"

$sourceDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$installDir = Join-Path $env:LOCALAPPDATA "Programs\FlashPin"

Get-Process -Name "flashpin", "pixpin-rs" -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 300

New-Item -ItemType Directory -Path (Join-Path $installDir "models") -Force | Out-Null
Copy-Item -Path (Join-Path $sourceDir "flashpin.exe") -Destination (Join-Path $installDir "flashpin.exe") -Force
Copy-Item -Path (Join-Path $sourceDir "models\*") -Destination (Join-Path $installDir "models\") -Force

$exePath = Join-Path $installDir "flashpin.exe"
$wsh = New-Object -ComObject WScript.Shell

$startMenuDir = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
$startShortcut = $wsh.CreateShortcut((Join-Path $startMenuDir "FlashPin.lnk"))
$startShortcut.TargetPath = $exePath
$startShortcut.WorkingDirectory = $installDir
$startShortcut.Description = "闪贴 (FlashPin) 截图、贴图与离线 PP-OCRv6 文字识别"
$startShortcut.Save()

$desktopDir = [Environment]::GetFolderPath("Desktop")
$desktopShortcut = $wsh.CreateShortcut((Join-Path $desktopDir "FlashPin.lnk"))
$desktopShortcut.TargetPath = $exePath
$desktopShortcut.WorkingDirectory = $installDir
$desktopShortcut.Description = "闪贴 (FlashPin) 截图与贴图"
$desktopShortcut.Save()

if ($AutoStart) {
    $runKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
    Set-ItemProperty -Path $runKey -Name "FlashPin" -Value "`"$exePath`""
}

Write-Host ""
Write-Host "闪贴 (FlashPin) 已安装到: $installDir" -ForegroundColor Green
Write-Host "已创建桌面与开始菜单快捷方式。"
if ($AutoStart) {
    Write-Host "已开启开机自启动 (HKCU Run)。"
} else {
    Write-Host "提示: 如需开机自启动，可运行 .\install.ps1 -AutoStart"
}
Write-Host "快捷键: Ctrl+Alt+S 截图 | Ctrl+Alt+O 截图并 OCR | F3 贴剪贴板 | Shift+F3 显隐贴图 | Ctrl+Alt+G 区域录屏"
'@

$uninstallScript = @'
$ErrorActionPreference = "Stop"

Get-Process -Name "flashpin", "pixpin-rs" -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 300

$installDir = Join-Path $env:LOCALAPPDATA "Programs\FlashPin"
$startShortcut = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\FlashPin.lnk"
$desktopShortcut = Join-Path ([Environment]::GetFolderPath("Desktop")) "FlashPin.lnk"
$runKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"

if (Test-Path $startShortcut) { Remove-Item $startShortcut -Force }
if (Test-Path $desktopShortcut) { Remove-Item $desktopShortcut -Force }
if (Get-ItemProperty -Path $runKey -Name "FlashPin" -ErrorAction SilentlyContinue) {
    Remove-ItemProperty -Path $runKey -Name "FlashPin" -ErrorAction SilentlyContinue
}
if (Test-Path $installDir) {
    Remove-Item -Path $installDir -Recurse -Force
}

Write-Host "闪贴 (FlashPin) 已完全卸载。" -ForegroundColor Green
'@

$readmeText = @"
闪贴 (FlashPin) v$Version 绿色便携版 / 安装包说明
================================================

一、直接运行（绿色免安装）
1. 双击本目录下的 flashpin.exe，程序会在系统托盘常驻运行（无黑框窗口）。
2. 默认自带离线 PP-OCRv6 识别模型与 ONNX Runtime（位于 models\ 目录），开箱即用。
3. 使用 release-dist 体积优化构建，单文件绿色便携，并在应用内支持 ~4-5 MB 增量热更新。

二、安装到本机（推荐方式二选一）
- 使用标准安装包 flashpin-v$Version-win64-setup.exe（无需管理员权限，支持系统「设置 → 应用」卸载）。
- 或在当前目录 PowerShell 运行：
    .\install.ps1
  如需开机自启动：
    .\install.ps1 -AutoStart
- 卸载：
    .\uninstall.ps1

三、在线热更新
- 托盘右键 → 「检查更新...」 或打开「偏好设置 → 关于与更新」填写 latest.json 清单地址。
- 发现新版后点击「立即下载并热更新」，仅拉取约 4-5 MB 的主程序包，自动校验 SHA-256 并保留全部配置、历史记录与本地 OCR 模型。

四、常用快捷键与核心功能
- 全局截图：Ctrl + Alt + S（支持在设置页「录制」自定义快捷键并即时热重载）
- 截图并自动 OCR：Ctrl + Alt + O（常驻热引擎 + 批量识别加速）
- 贴剪贴板内容到桌面：F3（图片贴图或纯文本渲染便签）
- 全局隐藏 / 显示全部贴图：Shift + F3（老板键）
- 恢复最近关闭的贴图：Ctrl + Shift + T（或托盘菜单恢复最近 8 张）
- 区域 GIF / MP4 录屏：Ctrl + Alt + G
- 原位译文覆盖中按住 Space 键：临时隐藏译文对比原文，松开自动恢复

五、命令行用法（PowerShell）
  flashpin.exe --version
  flashpin.exe --help
  flashpin.exe --settings [--tab hotkeys|general|ocr|record|about]
  flashpin.exe --history
  flashpin.exe --pin-clipboard
  flashpin.exe --scroll --rect x,y,w,h [--auto-scroll]
  flashpin.exe --record --rect x,y,w,h [--fps 10|15|24|30] [--format gif|mp4]
  flashpin.exe --monitors
  flashpin.exe --snip [--auto-ocr]
  flashpin.exe --ocr <image.png> [--engine auto|paddle|windows] [--json]
"@

[System.IO.File]::WriteAllText((Join-Path $distDir "install.ps1"), $installScript, $utf8Bom)
[System.IO.File]::WriteAllText((Join-Path $distDir "uninstall.ps1"), $uninstallScript, $utf8Bom)
[System.IO.File]::WriteAllText((Join-Path $distDir "README.txt"), $readmeText, $utf8Bom)

Write-Host "[4/5] Building release archives, installer (if Inno Setup is present), and latest.json..."

$portableZip = Join-Path $artifactsDir "flashpin-v$Version-win64-portable.zip"
$appOnlyZip = Join-Path $artifactsDir "flashpin-v$Version-win64-app-only.zip"
$setupExe = Join-Path $artifactsDir "flashpin-v$Version-win64-setup.exe"
$latestJsonPath = Join-Path $artifactsDir "latest.json"
$shaSumsPath = Join-Path $artifactsDir "SHA256SUMS.txt"

Remove-Item -Force -ErrorAction SilentlyContinue $portableZip, $appOnlyZip, $setupExe, $latestJsonPath, $shaSumsPath

Compress-Archive -Path (Join-Path $distDir "*") -DestinationPath $portableZip -CompressionLevel Optimal -Force
Compress-Archive -Path (Join-Path $distDir "flashpin.exe") -DestinationPath $appOnlyZip -CompressionLevel Optimal -Force

$iscc = Get-Command iscc -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source -First 1
if (-not $iscc) {
    foreach ($cand in @(
        "C:\Program Files (x86)\Inno Setup 6\ISCC.exe",
        "C:\Program Files\Inno Setup 6\ISCC.exe"
    )) {
        if (Test-Path $cand) {
            $iscc = $cand
            break
        }
    }
}

$issPath = Join-Path $repoDir "installer\flashpin.iss"
$hasSetup = $false
if ($iscc -and (Test-Path $issPath)) {
    Write-Host "[4b] Running Inno Setup ($iscc)..."
    & $iscc "/DMyAppVersion=$Version" "/DDistDir=$distDir" "/DOutputDir=$artifactsDir" $issPath
    if ($LASTEXITCODE -eq 0 -and (Test-Path $setupExe)) {
        $hasSetup = $true
    } else {
        Write-Warning "ISCC exited with code $LASTEXITCODE; continuing without setup.exe"
    }
} else {
    Write-Host "[skip] Inno Setup (ISCC.exe) not found locally; portable & app-only packages generated (CI Windows runner builds setup.exe automatically)."
}

$appZipHash = (Get-FileHash -Path $appOnlyZip -Algorithm SHA256).Hash.ToLowerInvariant()
$baseDownloadUrl = "https://github.com/$RepoSlug/releases/download/v$Version"
$manifestObj = [ordered]@{
    version            = $Version
    pub_date           = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ")
    notes              = "闪贴 (FlashPin) v$Version：全新 Obsidian Glass 图标与极简浅色 UI、紧凑分组截图工具栏、跨应用原生拖拽发送、局部放大镜与动态文字水印、MP4 录屏同步录制系统声音与麦克风。"
    app_zip_url        = "$baseDownloadUrl/flashpin-v$Version-win64-app-only.zip"
    app_zip_sha256     = $appZipHash
    mirror_app_zip_url = "https://ghfast.top/$baseDownloadUrl/flashpin-v$Version-win64-app-only.zip"
    setup_url          = "$baseDownloadUrl/flashpin-v$Version-win64-setup.exe"
    models_version     = 1
}
$manifestJson = $manifestObj | ConvertTo-Json -Depth 4
[System.IO.File]::WriteAllText($latestJsonPath, $manifestJson, $utf8NoBom)

$sumLines = Get-ChildItem -Path $artifactsDir -File | Where-Object {
    $_.Extension -in @('.zip', '.exe')
} | Sort-Object Name | ForEach-Object {
    $h = (Get-FileHash -Path $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    "$h  $($_.Name)"
}
[System.IO.File]::WriteAllLines($shaSumsPath, $sumLines, $utf8NoBom)

Write-Host "[5/5] Portable bundle ($distDir):"
Get-ChildItem -Path $distDir -Recurse -File | ForEach-Object {
    $rel = $_.FullName.Substring($distDir.Length + 1)
    "{0,-45} {1,10:N0} bytes" -f $rel, $_.Length
}

Write-Host ""
Write-Host "Release artifacts ($artifactsDir):"
Get-ChildItem -Path $artifactsDir -File | Sort-Object Name | ForEach-Object {
    "{0,-45} {1,10:N0} bytes" -f $_.Name, $_.Length
}

# Notify Windows Explorer to flush cached .exe icon associations (harmless on CI runners)
try {
    Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class ShellIconRefresh {
    [DllImport("shell32.dll")]
    public static extern void SHChangeNotify(uint wEventId, uint uFlags, IntPtr dwItem1, IntPtr dwItem2);
}
"@ -ErrorAction SilentlyContinue
    [ShellIconRefresh]::SHChangeNotify(0x08000000, 0, [IntPtr]::Zero, [IntPtr]::Zero)
    if (Get-Command ie4uinit.exe -ErrorAction SilentlyContinue) {
        Start-Process -FilePath "ie4uinit.exe" -ArgumentList "-show" -NoNewWindow -ErrorAction SilentlyContinue | Out-Null
    }
} catch {}
