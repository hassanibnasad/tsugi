<#
.SYNOPSIS
    One-line installer for tsugi and git-tsugi on Windows (PowerShell 5.1 & 7+).

.DESCRIPTION
    Downloads the matching Windows x86_64 release archive and .sha256 file from
    GitHub Releases, verifies the SHA-256 checksum, installs tsugi.exe and
    git-tsugi.exe into ~/.local/bin (or -InstallDir), updates user PATH
    idempotently, and optionally runs `tsugi setup`.

    One-line usage:
      irm https://raw.githubusercontent.com/hassanibnasad/tsugi/main/install.ps1 | iex

    Optional environment overrides (useful with `irm ... | iex`):
      $env:TSUGI_VERSION = "0.4.0"
      $env:TSUGI_INSTALL_DIR = "$env:USERPROFILE\.local\bin"
      $env:TSUGI_FORCE = "1"
      $env:TSUGI_RUN_SETUP = "1"     # or "0" to skip prompt
      $env:TSUGI_NO_MODIFY_PATH = "1"
      $env:TSUGI_DRY_RUN = "1"
#>
param(
    [string]$Version = $env:TSUGI_VERSION,
    [string]$InstallDir = $env:TSUGI_INSTALL_DIR,
    [switch]$Force,
    [switch]$Setup,
    [switch]$SkipSetup,
    [switch]$NoModifyPath,
    [switch]$DryRun
)

function Test-TsugiChecksum {
    param(
        [Parameter(Mandatory = $true)][string]$FilePath,
        [Parameter(Mandatory = $true)][string]$ChecksumFilePath
    )

    $rawLine = Get-Content -LiteralPath $ChecksumFilePath -ErrorAction Stop |
        Where-Object { $_ -and $_.Trim().Length -gt 0 } |
        Select-Object -First 1
    if (-not $rawLine) {
        throw "Checksum file '$ChecksumFilePath' is empty."
    }

    $expected = ($rawLine.Trim() -split '\s+')[0].ToLowerInvariant()
    if ($expected -notmatch '^[0-9a-f]{64}$') {
        throw "Checksum file '$ChecksumFilePath' does not contain a valid SHA-256 digest."
    }

    $actual = (Get-FileHash -LiteralPath $FilePath -Algorithm SHA256 -ErrorAction Stop).Hash.ToLowerInvariant()
    if ($actual -ne $expected) {
        throw "SHA-256 checksum mismatch for '$FilePath'. Expected: $expected, Actual: $actual"
    }
}

function Add-TsugiToPath {
    param(
        [Parameter(Mandatory = $true)][string]$Dir,
        [switch]$DryRun
    )

    $normalize = {
        param([string]$p)
        $p.Trim().TrimEnd('\', '/').ToLowerInvariant()
    }
    $targetNorm = & $normalize $Dir

    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $entries = @()
    if ($userPath) {
        $entries = @($userPath -split ';' | ForEach-Object { $_.Trim() } | Where-Object { $_ -ne '' })
    }

    $alreadyInUser = $false
    foreach ($entry in $entries) {
        if ((& $normalize $entry) -eq $targetNorm) {
            $alreadyInUser = $true
            break
        }
    }

    if (-not $alreadyInUser) {
        if ($DryRun) {
            Write-Host "[dry-run] Would add '$Dir' to user PATH."
        } else {
            $updatedUserPath = (@($entries) + $Dir) -join ';'
            [Environment]::SetEnvironmentVariable("Path", $updatedUserPath, "User")
            Write-Host "Added '$Dir' to user PATH."
        }
    }

    $procEntries = @($env:Path -split ';' | ForEach-Object { $_.Trim() } | Where-Object { $_ -ne '' })
    $alreadyInSession = $false
    foreach ($entry in $procEntries) {
        if ((& $normalize $entry) -eq $targetNorm) {
            $alreadyInSession = $true
            break
        }
    }
    if (-not $alreadyInSession -and -not $DryRun) {
        $env:Path = (@($procEntries) + $Dir) -join ';'
    }
}

function Get-InstalledTsugiVersion {
    param([Parameter(Mandatory = $true)][string]$ExePath)

    if (-not (Test-Path -LiteralPath $ExePath)) {
        return $null
    }
    try {
        $out = & $ExePath --version 2>$null | Out-String
        if ($out -match '\b(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)\b') {
            return $matches[1]
        }
    } catch {
        return $null
    }
    return $null
}

function Invoke-TsugiInstall {
    param(
        [string]$Version,
        [string]$InstallDir,
        [bool]$Force,
        [bool]$Setup,
        [bool]$SkipSetup,
        [bool]$NoModifyPath,
        [bool]$DryRun
    )

    $prevEap = $ErrorActionPreference
    $ErrorActionPreference = "Stop"
    $repo = "hassanibnasad/tsugi"
    $archive = "tsugi-windows-x86_64.zip"
    $tempDir = $null

    try {
        # Ensure TLS 1.2 is enabled on Windows PowerShell 5.1
        try {
            [Net.ServicePointManager]::SecurityProtocol =
                [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
        } catch {
        }

        $isWin = if ($PSVersionTable.PSVersion.Major -ge 6) { [bool]$IsWindows } else { $true }
        if (-not $isWin) {
            throw "This installer is for Windows. On macOS/Linux run: curl -fsSL https://raw.githubusercontent.com/$repo/main/install.sh | sh"
        }

        $arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
        if ($arch -ne "AMD64") {
            throw "Unsupported Windows architecture '$arch'. Pre-built binaries are currently x86_64 (AMD64). Build from source with: cargo build --release"
        }

        if (-not $InstallDir -or $InstallDir.Trim().Length -eq 0) {
            $InstallDir = Join-Path $env:USERPROFILE ".local\bin"
        }
        $InstallDir = $InstallDir.Trim().TrimEnd('\', '/')

        if (-not $Version -or $Version.Trim().Length -eq 0) {
            $apiUrl = "https://api.github.com/repos/$repo/releases/latest"
            $release = Invoke-RestMethod -Uri $apiUrl -Headers @{ "User-Agent" = "tsugi-installer" } -UseBasicParsing
            if (-not $release.tag_name) {
                throw "Failed to determine latest release tag from $apiUrl"
            }
            $tag = $release.tag_name.Trim()
        } else {
            $clean = $Version.Trim()
            $tag = if ($clean.StartsWith("v")) { $clean } else { "v$clean" }
        }
        $targetVer = $tag.TrimStart('v')

        $baseUrl = "https://github.com/$repo/releases/download/$tag"
        $archiveUrl = "$baseUrl/$archive"
        $checksumUrl = "$archiveUrl.sha256"

        $tsugiExe = Join-Path $InstallDir "tsugi.exe"
        $gitTsugiExe = Join-Path $InstallDir "git-tsugi.exe"
        $installedVer = Get-InstalledTsugiVersion -ExePath $tsugiExe
        $alreadyCurrent = ($installedVer -eq $targetVer) -and (Test-Path -LiteralPath $gitTsugiExe) -and (-not $Force)

        if ($DryRun) {
            Write-Host "[dry-run] Target tag:      $tag"
            Write-Host "[dry-run] Install dir:     $InstallDir"
            Write-Host "[dry-run] Archive URL:     $archiveUrl"
            Write-Host "[dry-run] Checksum URL:    $checksumUrl"
            Write-Host "[dry-run] Installed ver:   $(if ($installedVer) { $installedVer } else { 'none' })"
            Write-Host "[dry-run] Skip download:   $alreadyCurrent"
            if (-not $NoModifyPath) {
                Add-TsugiToPath -Dir $InstallDir -DryRun
            }
            return
        }

        if ($alreadyCurrent) {
            Write-Host "tsugi v$targetVer is already installed at $InstallDir (skipping download; pass -Force or set TSUGI_FORCE=1 to reinstall)."
        } else {
            $tempDir = Join-Path ([IO.Path]::GetTempPath()) ("tsugi-install-" + [guid]::NewGuid().ToString("N"))
            New-Item -ItemType Directory -Force -Path $tempDir | Out-Null

            $archivePath = Join-Path $tempDir $archive
            $checksumPath = Join-Path $tempDir "$archive.sha256"
            $extractDir = Join-Path $tempDir "extract"

            Write-Host "Downloading tsugi $tag ($archive)..."
            Invoke-WebRequest -Uri $archiveUrl -OutFile $archivePath -Headers @{ "User-Agent" = "tsugi-installer" } -UseBasicParsing
            Invoke-WebRequest -Uri $checksumUrl -OutFile $checksumPath -Headers @{ "User-Agent" = "tsugi-installer" } -UseBasicParsing

            Write-Host "Verifying SHA-256 checksum..."
            Test-TsugiChecksum -FilePath $archivePath -ChecksumFilePath $checksumPath

            Write-Host "Extracting binaries to $InstallDir..."
            New-Item -ItemType Directory -Force -Path $extractDir | Out-Null
            Expand-Archive -LiteralPath $archivePath -DestinationPath $extractDir -Force

            $srcTsugi = Join-Path $extractDir "tsugi.exe"
            $srcGitTsugi = Join-Path $extractDir "git-tsugi.exe"
            if (-not (Test-Path -LiteralPath $srcTsugi) -or -not (Test-Path -LiteralPath $srcGitTsugi)) {
                throw "Archive did not contain expected tsugi.exe and git-tsugi.exe binaries."
            }

            New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
            try {
                Copy-Item -LiteralPath $srcTsugi -Destination $tsugiExe -Force
                Copy-Item -LiteralPath $srcGitTsugi -Destination $gitTsugiExe -Force
            } catch {
                throw "Failed to install binaries into '$InstallDir'. If tsugi is currently running, close it and re-run. Details: $_"
            }

            Write-Host "Installed tsugi v$targetVer and git-tsugi to $InstallDir."
        }

        if (-not $NoModifyPath) {
            Add-TsugiToPath -Dir $InstallDir
        }

        $verOut = (& $tsugiExe --version 2>$null | Out-String).Trim()
        if ($verOut) {
            Write-Host "Verified: $verOut"
        }

        $isInteractive = [Environment]::UserInteractive -and -not [Console]::IsInputRedirected -and ($env:CI -ne "true") -and ($env:CI -ne "1")

        if ($Setup) {
            & $tsugiExe setup
        } elseif ($SkipSetup) {
            Write-Host "Next step: run 'tsugi setup' to download the AI model (~2 GB)."
        } elseif (-not $alreadyCurrent -and $isInteractive) {
            $answer = Read-Host "Download AI model (~2 GB) now? [Y/n]"
            if ($null -eq $answer -or $answer.Trim() -eq "" -or $answer.Trim().ToLowerInvariant() -in @("y", "yes")) {
                & $tsugiExe setup
            } else {
                Write-Host "Skipped. Run 'tsugi setup' whenever you're ready."
            }
        } elseif (-not $alreadyCurrent) {
            Write-Host "Next step: run 'tsugi setup' to download the AI model (~2 GB)."
        }
    } finally {
        $ErrorActionPreference = $prevEap
        if ($tempDir -and (Test-Path -LiteralPath $tempDir)) {
            Remove-Item -LiteralPath $tempDir -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

$forceFlag = [bool]$Force -or ($env:TSUGI_FORCE -eq "1")
$setupFlag = [bool]$Setup -or ($env:TSUGI_RUN_SETUP -eq "1")
$skipSetupFlag = [bool]$SkipSetup -or ($env:TSUGI_RUN_SETUP -eq "0")
$noModifyPathFlag = [bool]$NoModifyPath -or ($env:TSUGI_NO_MODIFY_PATH -eq "1")
$dryRunFlag = [bool]$DryRun -or ($env:TSUGI_DRY_RUN -eq "1")

Invoke-TsugiInstall `
    -Version $Version `
    -InstallDir $InstallDir `
    -Force $forceFlag `
    -Setup $setupFlag `
    -SkipSetup $skipSetupFlag `
    -NoModifyPath $noModifyPathFlag `
    -DryRun $dryRunFlag
