<#
.SYNOPSIS
  FlowState authenticated installer and onboarding helper for Windows x86_64.
.DESCRIPTION
  Downloads FlowState CLI (and optional Desktop GUI) from your FlowState server
  using your active web session token (held only in memory, never saved to disk
  or passed in URLs), verifies SHA-256 and size, updates User PATH, and guides
  you through connecting your first repository.
#>
param(
  [string]$Server = $env:FORGE_SERVER,
  [switch]$Gui,
  [switch]$SkipOnboarding,
  [string]$InstallDir = (Join-Path $env:LOCALAPPDATA "FlowState\bin")
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
$MaxAssetBytes = 268435456L

function Test-ValidOrigin([string]$Url) {
  $u = $Url.Trim().TrimEnd('/')
  if ([string]::IsNullOrWhiteSpace($u)) { throw "Server URL cannot be empty." }
  if ($u -match '[\\@#?\s]') {
    throw "Server URL must be a plain origin without credentials, query, fragment, or backslash."
  }
  $uri = $null
  if (-not [Uri]::TryCreate($u, [UriKind]::Absolute, [ref]$uri)) {
    throw "Server URL is not a valid absolute URL."
  }
  if (-not [string]::IsNullOrEmpty($uri.UserInfo) -or -not [string]::IsNullOrEmpty($uri.Query) -or -not [string]::IsNullOrEmpty($uri.Fragment)) {
    throw "Server URL must not include credentials, query, or fragment."
  }
  if ($uri.AbsolutePath -notin @("", "/")) {
    throw "Server URL must be a plain origin without a path."
  }
  $isLoopback = $uri.Host -in @("127.0.0.1", "localhost", "::1", "[::1]")
  if (-not ($uri.Scheme -eq "https" -or ($uri.Scheme -eq "http" -and $isLoopback))) {
    throw "Server URL must use HTTPS (or loopback HTTP for local development)."
  }
  return $u
}

function Read-SessionSecret {
  if (-not [string]::IsNullOrWhiteSpace($env:FORGE_SESSION)) {
    $tok = $env:FORGE_SESSION.Trim()
    Remove-Item Env:FORGE_SESSION -ErrorAction SilentlyContinue
    return $tok
  }
  $sec = Read-Host "Paste your FlowState web session token (hidden, RAM only)" -AsSecureString
  $bstr = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($sec)
  try {
    return ([Runtime.InteropServices.Marshal]::PtrToStringAuto($bstr)).Trim()
  } finally {
    [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($bstr)
  }
}

function Assert-ValidAsset([object]$Asset) {
  $name = [string]$Asset.name
  if ($name -notmatch '^[a-z0-9][a-z0-9._-]{0,79}$' -or $name.Contains('..')) {
    throw "Manifest contains invalid asset name: $name"
  }
  $sha = [string]$Asset.sha256
  if ($sha -notmatch '^[0-9a-f]{64}$') {
    throw "Manifest contains invalid SHA-256 digest for $name."
  }
  $size = [long]$Asset.size
  if ($size -le 0 -or $size -gt $MaxAssetBytes) {
    throw "Manifest contains invalid asset size for $name."
  }
}

function Download-And-Verify {
  param(
    [string]$BaseUrl,
    [hashtable]$Headers,
    [object]$Asset,
    [string]$DestPath
  )
  Assert-ValidAsset $Asset
  $url = "$BaseUrl/api/v1/releases/latest/$($Asset.name)"
  $tmp = "$DestPath.download.$([Guid]::NewGuid().ToString('N'))"
  Write-Host "Downloading $($Asset.name) ($([Math]::Round([long]$Asset.size / 1MB, 1)) MB)..." -ForegroundColor Cyan
  try {
    Invoke-WebRequest -Uri $url -Headers $Headers -OutFile $tmp -MaximumRedirection 0 -UseBasicParsing
    $actualSize = (Get-Item $tmp).Length
    if ($actualSize -ne [long]$Asset.size) {
      throw "Size mismatch for $($Asset.name)! Expected $($Asset.size), got $actualSize."
    }
    $actualHash = (Get-FileHash -Path $tmp -Algorithm SHA256).Hash.ToLowerInvariant()
    $expectedHash = ([string]$Asset.sha256).ToLowerInvariant()
    if ($actualHash -ne $expectedHash) {
      throw "SHA-256 mismatch for $($Asset.name)! Expected $expectedHash, got $actualHash."
    }
    Move-Item -Path $tmp -Destination $DestPath -Force
    Write-Host "  Verified SHA-256 OK -> $DestPath" -ForegroundColor Green
  } catch {
    if (Test-Path $tmp) { Remove-Item -Path $tmp -Force -ErrorAction SilentlyContinue }
    throw
  }
}

Write-Host ""
Write-Host "FlowState Setup (Windows x86_64)" -ForegroundColor Magenta
Write-Host "--------------------------------" -ForegroundColor DarkGray

if ([string]::IsNullOrWhiteSpace($Server)) {
  $Server = Read-Host "FlowState server URL (e.g. https://flowstate.chronaxis.id)"
}
$origin = Test-ValidOrigin $Server

if (-not $Gui -and [Environment]::UserInteractive) {
  $ans = Read-Host "Also install FlowState Desktop GUI? [Y/n]"
  if ([string]::IsNullOrWhiteSpace($ans) -or $ans -match '^(y|yes)$') {
    $Gui = $true
  }
}

$sessionToken = Read-SessionSecret
if ($sessionToken -notmatch '^flowstate_session_v1_[0-9a-f]{64}$') {
  $sessionToken = $null
  throw "A valid FlowState web session token (flowstate_session_v1_ + 64 lowercase hex) is required."
}

$headers = @{ Authorization = "Bearer $sessionToken" }
$guiPath = $null
try {
  $manifestResp = Invoke-RestMethod -Uri "$origin/api/v1/releases" -Headers $headers -MaximumRedirection 0 -Method Get
  if (-not $manifestResp.configured -or $null -eq $manifestResp.latest) {
    throw "No release bundle is currently published on $origin."
  }
  $latest = $manifestResp.latest
  Write-Host "Latest release: $($latest.version)" -ForegroundColor White

  $cliAsset = $latest.assets | Where-Object { $_.os -eq "windows" -and $_.arch -eq "x86_64" -and $_.component -eq "cli" } | Select-Object -First 1
  if ($null -eq $cliAsset) { throw "Manifest does not contain a Windows x86_64 CLI binary." }

  New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
  $flowPath = Join-Path $InstallDir "flow.exe"
  Download-And-Verify -BaseUrl $origin -Headers $headers -Asset $cliAsset -DestPath $flowPath

  if ($Gui) {
    $guiAsset = $latest.assets | Where-Object { $_.os -eq "windows" -and $_.arch -eq "x86_64" -and $_.component -eq "desktop" } | Select-Object -First 1
    if ($null -eq $guiAsset) {
      Write-Warning "Manifest does not contain a Windows x86_64 GUI binary; skipping GUI."
    } else {
      $guiPath = Join-Path $InstallDir "flowstate-desktop.exe"
      Download-And-Verify -BaseUrl $origin -Headers $headers -Asset $guiAsset -DestPath $guiPath
      try {
        $startMenu = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\FlowState.lnk"
        $shell = New-Object -ComObject WScript.Shell
        $sc = $shell.CreateShortcut($startMenu)
        $sc.TargetPath = $guiPath
        $sc.WorkingDirectory = $HOME
        $sc.Description = "FlowState Desktop VCS Workbench"
        $sc.Save()
        Write-Host "  Created Start Menu shortcut: FlowState" -ForegroundColor Green
      } catch {
        Write-Warning "Could not create Start Menu shortcut: $($_.Exception.Message)"
      }
    }
  }
} finally {
  $headers = $null
  $sessionToken = $null
  Remove-Item Env:FORGE_SESSION -ErrorAction SilentlyContinue
  [GC]::Collect()
}

# Update User PATH cleanly without duplicates
$userPath = [Environment]::GetEnvironmentVariable("Path", "User")
$parts = @()
if (-not [string]::IsNullOrWhiteSpace($userPath)) {
  $parts = $userPath.Split(';') | Where-Object { -not [string]::IsNullOrWhiteSpace($_) }
}
if ($parts -notcontains $InstallDir) {
  $newPath = (($parts + $InstallDir) -join ';')
  [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
  $env:Path = "$InstallDir;$env:Path"
  Write-Host "Added $InstallDir to your User PATH (restart open terminals to pick it up)." -ForegroundColor Green
} else {
  $env:Path = "$InstallDir;$env:Path"
  Write-Host "$InstallDir is already in your User PATH." -ForegroundColor DarkGray
}

if (-not $SkipOnboarding) {
  Write-Host ""
  Write-Host "Installation complete! Next steps:" -ForegroundColor Magenta
  Write-Host "  1. Create a scoped CLI token on $origin -> Token CLI."
  Write-Host "  2. In your project terminal:"
  Write-Host "       `$env:FORGE_SERVER = `"$origin`"" -ForegroundColor Gray
  Write-Host "       `$env:FORGE_TOKEN  = `"<your-pat-token>`"" -ForegroundColor Gray
  Write-Host "       flow init" -ForegroundColor Gray
  Write-Host "       flow ignore init --detect" -ForegroundColor Gray
  Write-Host "       flow connect" -ForegroundColor Gray
  Write-Host "       flow add ." -ForegroundColor Gray
  Write-Host "       flow commit -m `"initial commit`"" -ForegroundColor Gray
  Write-Host "       flow push" -ForegroundColor Gray
  Write-Host ""
  Write-Host "Note: Binaries are currently unsigned; SHA-256 integrity was verified above." -ForegroundColor DarkYellow
  Write-Host "If Windows SmartScreen prompts on first launch, choose 'More info' -> 'Run anyway'." -ForegroundColor DarkYellow
  if ($guiPath -and (Test-Path $guiPath)) {
    Write-Host ""
    $launch = Read-Host "Launch FlowState Desktop now? [Y/n]"
    if ([string]::IsNullOrWhiteSpace($launch) -or $launch -match '^(y|yes)$') {
      Start-Process -FilePath $guiPath | Out-Null
    }
  }
}
