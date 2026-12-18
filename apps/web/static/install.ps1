# Usage: irm https://YOUR-PEEP-HOST/install.ps1 | iex
# Or save this file, inspect it, then run: .\install.ps1
# Installs the latest Peep for Windows x64 into %LOCALAPPDATA%\Programs\Peep with a Start menu
# shortcut, and removes the old Tauri app if present. The configuration in %APPDATA%\peep is kept.
# No execution-policy or signature checks are bypassed.
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'

if ($env:OS -ne 'Windows_NT') {
    throw 'This installer is for Windows only.'
}
if (-not [Environment]::Is64BitOperatingSystem -or $env:PROCESSOR_ARCHITECTURE -eq 'ARM64' -or $env:PROCESSOR_ARCHITEW6432 -eq 'ARM64') {
    throw 'Peep requires an x64 Windows system.'
}
foreach ($command in 'Invoke-RestMethod', 'Invoke-WebRequest', 'Get-AuthenticodeSignature', 'Get-FileHash', 'Start-Process') {
    if (-not (Get-Command $command -ErrorAction SilentlyContinue)) {
        throw "Missing required PowerShell command: $command"
    }
}
# Windows PowerShell 5.1 may otherwise negotiate obsolete TLS versions.
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
$tempDirectory = Join-Path ([IO.Path]::GetTempPath()) ('peep-install-' + [guid]::NewGuid().ToString('N'))
try {
    # Resolve the assets via the API: GitHub's latest/download redirect can cache the previous release.
    # The API allows 60 anonymous requests an hour per IP (shared by everyone behind the same NAT);
    # past that, fall back to the redirect.
    try {
        $release = Invoke-RestMethod -Uri 'https://api.github.com/repos/EaeDave/peep/releases/latest' -Headers @{ 'User-Agent' = 'Peep-Installer' } -UseBasicParsing
    } catch {
        Write-Warning 'GitHub API unavailable (rate limit?); downloading the latest release directly.'
        $release = $null
    }
    New-Item -ItemType Directory -Path $tempDirectory | Out-Null
    function Get-ReleaseAsset([string]$name) {
        if ($null -eq $release) {
            $download = [uri]"https://github.com/EaeDave/peep/releases/latest/download/$name"
            $path = Join-Path $tempDirectory $name
            Invoke-WebRequest -Uri $download -OutFile $path -UseBasicParsing
            return $path
        }
        $assets = @($release.assets | Where-Object { $_.name -ceq $name })
        if ($assets.Count -ne 1) {
            throw "The latest release must contain exactly one $name."
        }
        $download = [uri]$assets[0].browser_download_url
        if ($download.Scheme -ne 'https' -or $download.Host -ne 'github.com' -or -not $download.AbsolutePath.StartsWith('/EaeDave/peep/releases/download/', [StringComparison]::OrdinalIgnoreCase)) {
            throw 'The release returned an unexpected download URL.'
        }
        $path = Join-Path $tempDirectory $name
        Invoke-WebRequest -Uri $download -OutFile $path -UseBasicParsing
        $path
    }
    $downloaded = Get-ReleaseAsset 'peep-windows-x86_64.exe'
    $sums = Get-ReleaseAsset 'SHA256SUMS'
    $expected = $null
    foreach ($line in Get-Content -LiteralPath $sums) {
        if ($line -match '^([0-9a-f]{64})  peep-windows-x86_64\.exe$') {
            $expected = $Matches[1]
        }
    }
    $actual = (Get-FileHash -LiteralPath $downloaded -Algorithm SHA256).Hash.ToLowerInvariant()
    if (-not $expected -or $actual -ne $expected) {
        throw 'Checksum mismatch. Nothing was installed.'
    }
    $signature = Get-AuthenticodeSignature -LiteralPath $downloaded
    if ($signature.Status -eq 'NotSigned') {
        Write-Warning 'This Peep release is unsigned. Windows cannot verify its publisher. Only continue if you trust EaeDave/peep and this release.'
        if ((Read-Host 'Install the unsigned app? Type YES to continue') -cne 'YES') {
            throw 'Installation cancelled. Nothing was installed.'
        }
    } elseif ($signature.Status -ne 'Valid') {
        throw "Windows rejected the app signature ($($signature.Status)). Nothing was installed."
    }

    # The old Tauri app (per-user NSIS install). Its silent uninstaller keeps app data; _?= keeps it
    # in place so -Wait really waits. It also closes the old app if it is running.
    $tauri = Get-ItemProperty -LiteralPath 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Peep' -ErrorAction SilentlyContinue
    if ($tauri -and $tauri.InstallLocation) {
        $oldDirectory = $tauri.InstallLocation.Trim('"')
        $uninstaller = Join-Path $oldDirectory 'uninstall.exe'
        if (Test-Path -LiteralPath $uninstaller) {
            Write-Host 'Removing the old Peep app...'
            Start-Process -FilePath $uninstaller -ArgumentList "/S _?=$oldDirectory" -Wait
            Remove-Item -LiteralPath $uninstaller -Force -ErrorAction SilentlyContinue
            Remove-Item -LiteralPath $oldDirectory -ErrorAction SilentlyContinue
        }
    }
    $machineWide = Get-ItemProperty -Path 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*' -ErrorAction SilentlyContinue |
        Where-Object { $_.DisplayName -eq 'Peep' }
    if ($machineWide) {
        Write-Warning 'An older Peep installed for all users is still present. Remove it in Settings > Apps.'
    }

    $directory = Join-Path $env:LOCALAPPDATA 'Programs\Peep'
    New-Item -ItemType Directory -Path $directory -Force | Out-Null
    $target = Join-Path $directory 'peep.exe'
    $previous = Join-Path $directory 'peep.old.exe'
    # A running peep.exe cannot be overwritten, but it can be renamed away.
    Remove-Item -LiteralPath $previous -Force -ErrorAction SilentlyContinue
    if (Test-Path -LiteralPath $target) {
        Move-Item -LiteralPath $target -Destination $previous -Force
    }
    # Keeps the internet-zone mark a browser download would have, so SmartScreen still checks it.
    Set-Content -LiteralPath $downloaded -Stream Zone.Identifier -Value "[ZoneTransfer]`r`nZoneId=3" -Encoding ASCII
    Move-Item -LiteralPath $downloaded -Destination $target
    Remove-Item -LiteralPath $previous -Force -ErrorAction SilentlyContinue

    $shell = New-Object -ComObject WScript.Shell
    $shortcut = $shell.CreateShortcut((Join-Path ([Environment]::GetFolderPath('Programs')) 'Peep.lnk'))
    $shortcut.TargetPath = $target
    $shortcut.WorkingDirectory = $directory
    $shortcut.Save()
    # Private-room links (peep://) open the app, for this user only; the app also registers itself on startup.
    # The app is already installed here: a failure only leaves the links for the app to register on startup.
    try {
        $classes = 'HKCU:\Software\Classes\peep'
        New-Item -Path "$classes\shell\open\command" -Force | Out-Null
        Set-ItemProperty -LiteralPath $classes -Name '(default)' -Value 'URL:Peep'
        Set-ItemProperty -LiteralPath $classes -Name 'URL Protocol' -Value ''
        Set-ItemProperty -LiteralPath "$classes\shell\open\command" -Name '(default)' -Value "`"$target`" `"%1`""
    } catch {
        Write-Warning "Could not register peep:// links (the app retries on startup): $_"
    }
    $version = if ($release) { $release.tag_name } else { '(latest)' }
    Write-Host "Peep $version installed. Open it from the Start menu. Existing configuration was preserved."
} finally {
    if (Test-Path -LiteralPath $tempDirectory) {
        Remove-Item -LiteralPath $tempDirectory -Recurse -Force
    }
}
