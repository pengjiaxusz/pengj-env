# tools/install.ps1
#
# pengj-env One-Liner Quick Installer & Updater for Windows (ADR-0007)
#
# Usage:
#   irm https://github.com/pengjiaxusz/pengj-env/releases/latest/download/install.ps1 | iex
#   $env:PENGJ_ENV_VERSION="v0.2.0"; irm https://github.com/pengjiaxusz/pengj-env/releases/latest/download/install.ps1 | iex

$ErrorActionPreference = "Stop"
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$Repo = "pengjiaxusz/pengj-env"
$InstallDir = if ($env:PENGJ_ENV_INSTALL_DIR) {
    $env:PENGJ_ENV_INSTALL_DIR
} else {
    Join-Path $env:LOCALAPPDATA "pengj-env\bin"
}

$Version = $env:PENGJ_ENV_VERSION
if ($Version) {
    $Tag = if ($Version.StartsWith("v")) { $Version } else { "v$Version" }
    $BaseUrl = "https://github.com/$Repo/releases/download/$Tag"
} else {
    $BaseUrl = "https://github.com/$Repo/releases/latest/download"
}

$RawArch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString().ToLowerInvariant()
switch ($RawArch) {
    "x64"   { $AssetName = "pengj-env-windows-x86_64.zip" }
    "arm64" { $AssetName = "pengj-env-windows-arm64.zip" }
    default {
        throw "Unsupported Windows architecture '$RawArch' (supported: x64, arm64)."
    }
}

function Download-File {
    param(
        [Parameter(Mandatory = $true)][string]$Url,
        [Parameter(Mandatory = $true)][string]$Destination
    )
    $curlExe = Join-Path $env:SystemRoot "System32\curl.exe"
    if (Test-Path $curlExe) {
        $proc = Start-Process -FilePath $curlExe `
            -ArgumentList @("-fsSL", "--connect-timeout", "15", "--max-time", "120", "-o", $Destination, $Url) `
            -NoNewWindow -Wait -PassThru
        if ($proc.ExitCode -eq 0 -and (Test-Path $Destination)) {
            return
        }
    }
    Invoke-WebRequest -Uri $Url -OutFile $Destination -UseBasicParsing
}

function Install-BinaryAtomic {
    param(
        [Parameter(Mandatory = $true)][string]$SourcePath,
        [Parameter(Mandatory = $true)][string]$DestPath
    )
    $backupPath = "$DestPath.old"
    if (Test-Path $backupPath) {
        Remove-Item -LiteralPath $backupPath -Force -ErrorAction SilentlyContinue
    }
    if (Test-Path $DestPath) {
        Move-Item -LiteralPath $DestPath -Destination $backupPath -Force
    }
    try {
        Move-Item -LiteralPath $SourcePath -Destination $DestPath -Force
    } catch {
        if ((Test-Path $backupPath) -and -not (Test-Path $DestPath)) {
            Move-Item -LiteralPath $backupPath -Destination $DestPath -Force -ErrorAction SilentlyContinue
        }
        throw
    }
}

$TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("pengj-env-install-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $TmpDir | Out-Null

try {
    $SumsPath = Join-Path $TmpDir "SHA256SUMS.txt"
    $ArchivePath = Join-Path $TmpDir $AssetName

    Write-Host "--> Downloading checksum manifest ($BaseUrl/SHA256SUMS.txt)..." -ForegroundColor Cyan
    Download-File -Url "$BaseUrl/SHA256SUMS.txt" -Destination $SumsPath

    $ExpectedHash = $null
    foreach ($line in Get-Content -LiteralPath $SumsPath) {
        $trimmed = $line.Trim()
        if (-not $trimmed -or $trimmed.StartsWith("#")) { continue }
        $parts = $trimmed -split '\s+', 2
        if ($parts.Count -eq 2) {
            $name = $parts[1].Trim().TrimStart('*')
            if ($name -eq $AssetName) {
                $ExpectedHash = $parts[0].ToLowerInvariant()
                break
            }
        }
    }
    if (-not $ExpectedHash) {
        throw "SHA256SUMS.txt does not contain an entry for '$AssetName'."
    }

    Write-Host "--> Downloading $AssetName..." -ForegroundColor Cyan
    Download-File -Url "$BaseUrl/$AssetName" -Destination $ArchivePath

    $ActualHash = (Get-FileHash -LiteralPath $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($ActualHash -ne $ExpectedHash) {
        throw "SHA-256 verification failed for $AssetName (expected: $ExpectedHash, actual: $ActualHash)."
    }
    Write-Host "--> SHA-256 verified: $ActualHash" -ForegroundColor Green

    $ExtractDir = Join-Path $TmpDir "extracted"
    Expand-Archive -LiteralPath $ArchivePath -DestinationPath $ExtractDir -Force

    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null

    foreach ($binName in @("pengj-env.exe", "pengj-env-gui.exe")) {
        $nested = Join-Path (Join-Path $ExtractDir "pengj-env") $binName
        $flat = Join-Path $ExtractDir $binName
        $src = if (Test-Path $nested) { $nested } elseif (Test-Path $flat) { $flat } else {
            throw "Extracted archive missing required binary '$binName'."
        }
        $staged = Join-Path $InstallDir "$binName.new"
        Copy-Item -LiteralPath $src -Destination $staged -Force
        Install-BinaryAtomic -SourcePath $staged -DestPath (Join-Path $InstallDir $binName)
    }

    # 将安装目录幂等写入当前用户的 PATH
    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $segments = if ($userPath) { $userPath.Split(';') | Where-Object { $_ } } else { @() }
    if (-not ($segments | Where-Object { $_.TrimEnd('\') -ieq $InstallDir.TrimEnd('\') })) {
        $newPath = if ($userPath) { "$userPath;$InstallDir" } else { $InstallDir }
        [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
        $env:Path = "$env:Path;$InstallDir"
        Write-Host "--> Added $InstallDir to user PATH." -ForegroundColor Yellow
    }

    Write-Host ""
    Write-Host "Installed pengj-env.exe and pengj-env-gui.exe to: $InstallDir" -ForegroundColor Green
    & (Join-Path $InstallDir "pengj-env.exe") --version
} finally {
    Remove-Item -LiteralPath $TmpDir -Recurse -Force -ErrorAction SilentlyContinue
}
