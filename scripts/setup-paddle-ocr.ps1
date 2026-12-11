param(
    [string]$TargetDir = $(Join-Path $env:LOCALAPPDATA "FlashPin\models"),
    [ValidateSet("v6", "v5")]
    [string]$Version = "v6",
    [ValidateSet("tiny", "small", "medium", "mobile", "server")]
    [string]$Tier = "small",
    [switch]$DirectML
)

$ErrorActionPreference = "Stop"
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

New-Item -ItemType Directory -Force -Path $TargetDir | Out-Null
Write-Host "Target directory: $TargetDir"

function Invoke-DownloadFile {
    param(
        [string[]]$Urls,
        [string]$DestPath
    )
    if ((Test-Path $DestPath) -and ((Get-Item $DestPath).Length -gt 0)) {
        Write-Host "[skip] Already exists: $DestPath"
        return
    }
    $tmp = "$DestPath.download"
    $curl = Get-Command curl.exe -ErrorAction SilentlyContinue
    if ($null -eq $curl) {
        throw "curl.exe not found on PATH"
    }

    foreach ($url in $Urls) {
        if (Test-Path $tmp) { Remove-Item -Force $tmp }
        Write-Host "[download] $url -> $DestPath"
        & $curl.Source -fL --retry 3 --connect-timeout 20 --max-time 180 -sS -o $tmp $url
        if (($LASTEXITCODE -eq 0) -and (Test-Path $tmp) -and ((Get-Item $tmp).Length -gt 0)) {
            Move-Item -Force $tmp $DestPath
            return
        }
        Write-Warning "Mirror failed (exit=$LASTEXITCODE): $url"
    }
    if (Test-Path $tmp) { Remove-Item -Force $tmp }
    throw "All download mirrors failed for $DestPath"
}

# 1. ONNX Runtime win-x64 native DLLs from NuGet (DirectML GPU build when -DirectML is set, else CPU 1.31.1)
$ortDllPath = Join-Path $TargetDir "onnxruntime.dll"
$needOrtDownload = $DirectML -or (-not ((Test-Path $ortDllPath) -and ((Get-Item $ortDllPath).Length -gt 0)))
if ($needOrtDownload) {
    $pkgName = if ($DirectML) { "microsoft.ml.onnxruntime.directml" } else { "microsoft.ml.onnxruntime" }
    $pkgVer = if ($DirectML) { "1.20.1" } else { "1.31.1" }
    $nupkgUrls = @(
        "https://repo.huaweicloud.com/artifactory/api/nuget/v3/nuget-remote/$pkgName/$pkgVer/$pkgName.$pkgVer.nupkg",
        "https://api.nuget.org/v3-flatcontainer/$pkgName/$pkgVer/$pkgName.$pkgVer.nupkg"
    )
    $nupkgPath = Join-Path $TargetDir "$pkgName.$pkgVer.nupkg"
    Invoke-DownloadFile -Urls $nupkgUrls -DestPath $nupkgPath

    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [System.IO.Compression.ZipFile]::OpenRead($nupkgPath)
    try {
        foreach ($entry in $zip.Entries) {
            if ($entry.FullName -match '^runtimes/win-x64/native/(onnxruntime\.dll|onnxruntime_providers_shared\.dll|DirectML\.dll)$') {
                $outFile = Join-Path $TargetDir $Matches[1]
                Write-Host "[extract] $($entry.FullName) -> $outFile"
                [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $outFile, $true)
            }
        }
    } finally {
        $zip.Dispose()
    }
    Remove-Item -Force -ErrorAction SilentlyContinue $nupkgPath
} else {
    Write-Host "[skip] Already exists: $ortDllPath"
}

if (-not ((Test-Path $ortDllPath) -and ((Get-Item $ortDllPath).Length -gt 0))) {
    throw "Failed to extract onnxruntime.dll into $TargetDir"
}

# 2. RapidOCR PP-OCRv6 (default) or PP-OCRv5 ONNX models (embedded 'character' metadata dictionary)
$baseUrl = "https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/master/onnx"
if ($Version -eq "v6") {
    $v6Tier = if ($Tier -in @("tiny", "small", "medium")) { $Tier } else { "small" }
    $detRel = "PP-OCRv6/det/PP-OCRv6_det_$v6Tier.onnx"
    $recRel = "PP-OCRv6/rec/PP-OCRv6_rec_$v6Tier.onnx"
} else {
    $v5Tier = if ($Tier -eq "server") { "server" } else { "mobile" }
    $detRel = "PP-OCRv5/det/ch_PP-OCRv5_det_$v5Tier.onnx"
    $recRel = "PP-OCRv5/rec/ch_PP-OCRv5_rec_$v5Tier.onnx"
}

$detFile = Split-Path -Leaf $detRel
$recFile = Split-Path -Leaf $recRel

Invoke-DownloadFile -Urls @("$baseUrl/$detRel") -DestPath (Join-Path $TargetDir $detFile)
Invoke-DownloadFile -Urls @("$baseUrl/$recRel") -DestPath (Join-Path $TargetDir $recFile)

Write-Host "`nSetup complete ($Version / $Tier). Installed artifacts:"
Get-ChildItem $TargetDir | Select-Object Name,Length | Format-Table -AutoSize
