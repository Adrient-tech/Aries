$ErrorActionPreference = "Stop"
$releaseBaseUrl = if ($env:ARIES_RELEASE_BASE_URL) {
    $env:ARIES_RELEASE_BASE_URL.TrimEnd("/")
} else {
    "https://github.com/Adrient-tech/Aries/releases/latest/download"
}
$architecture = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
$target = switch ($architecture) {
    "X64" { "x86_64-pc-windows-msvc" }
    "Arm64" { "aarch64-pc-windows-msvc" }
    default { throw "Unsupported Windows architecture: $architecture" }
}
$assetName = "aries-$target.zip"
$installDir = if ($env:ARIES_INSTALL_DIR) {
    $env:ARIES_INSTALL_DIR
} else {
    Join-Path $env:LOCALAPPDATA "Aries\bin"
}
$tempDir = Join-Path ([System.IO.Path]::GetTempPath()) (
    "aries-install-" + [System.Guid]::NewGuid().ToString("N")
)

New-Item -ItemType Directory -Path $tempDir | Out-Null
try {
    $archivePath = Join-Path $tempDir $assetName
    $extractDir = Join-Path $tempDir "package"

    Write-Host "Downloading $assetName..."
    Invoke-WebRequest -UseBasicParsing -Uri "$releaseBaseUrl/$assetName" -OutFile $archivePath

    Expand-Archive -LiteralPath $archivePath -DestinationPath $extractDir
    $packageDirs = @(
        Get-ChildItem -LiteralPath $extractDir -Directory |
            Where-Object { Test-Path -LiteralPath (Join-Path $_.FullName "aries-engine.exe") }
    )
    if ($packageDirs.Count -ne 1) {
        throw "Downloaded archive does not contain a single Aries package."
    }
    $packageDir = $packageDirs[0].FullName

    New-Item -ItemType Directory -Force -Path $installDir | Out-Null
    Copy-Item -LiteralPath (Join-Path $packageDir "aries-engine.exe") `
        -Destination (Join-Path $installDir "aries-engine.exe") -Force
    Write-Host "Installed aries-engine to $(Join-Path $installDir 'aries-engine.exe')"

    $pathEntries = $env:PATH -split ";"
    if ($installDir -notin $pathEntries) {
        Write-Host "Add $installDir to PATH, then run: aries-engine --version"
    }
} finally {
    if (Test-Path -LiteralPath $tempDir) {
        Remove-Item -LiteralPath $tempDir -Recurse -Force
    }
}
