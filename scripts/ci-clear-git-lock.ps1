$ErrorActionPreference = 'Stop'

function Get-CheckoutItem([string]$Path) {
  try {
    return Get-Item -LiteralPath $Path -Force -ErrorAction Stop
  } catch [System.Management.Automation.ItemNotFoundException] {
    return $null
  } catch {
    Write-Host "::error::Cannot inspect ${Path}: $($_.Exception.Message)"
    exit 1
  }
}
function Get-CheckoutDirectory([string]$Path) {
  $item = Get-CheckoutItem $Path
  if ($null -eq $item) { return $null }
  if (-not $item.PSIsContainer) {
    Write-Host "::error::Not a directory: $Path"
    exit 1
  }
  try {
    $null = Get-ChildItem -LiteralPath $Path -Force -ErrorAction Stop
  } catch {
    Write-Host "::error::Cannot read ${Path}: $($_.Exception.Message)"
    exit 1
  }
  return $item
}
$workspace = Get-CheckoutDirectory $env:GITHUB_WORKSPACE
if ($null -eq $workspace) {
  $parent = Get-CheckoutDirectory (Split-Path -Parent $env:GITHUB_WORKSPACE)
  if ($null -eq $parent) {
    if ($env:RUNNER_WORKSPACE -and ($null -ne (Get-CheckoutDirectory $env:RUNNER_WORKSPACE))) { exit 0 }
    Write-Host "::error::Cannot confirm whether the workspace exists: $env:GITHUB_WORKSPACE"
    exit 1
  }
  exit 0
}
$gitDir = Join-Path $workspace.FullName '.git'
$gitItem = Get-CheckoutDirectory $gitDir
if ($null -eq $gitItem) { exit 0 }
$lockFile = Join-Path $gitDir 'config.lock'
$lockItem = Get-CheckoutItem $lockFile
if ($null -eq $lockItem) { exit 0 }
if ($lockItem.PSIsContainer) {
  Write-Host "::error::Not a file: $lockFile"
  exit 1
}
if (($gitItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
  Write-Host "::error::Refusing to remove a lock from a linked checkout: $gitDir"
  exit 1
}
$actualGit = & git -C $workspace.FullName rev-parse --git-dir 2>$null
if ($LASTEXITCODE -ne 0) {
  Write-Host "::error::Cannot resolve the git directory for $gitDir"
  exit 1
}
$actualGitDir = @($actualGit)[0]
if ($actualGitDir -ne '.git') {
  Write-Host "::error::Refusing to remove a lock from a different checkout: $gitDir resolves to $actualGitDir"
  exit 1
}
$prefixOutput = & git -C $workspace.FullName rev-parse --show-prefix 2>$null
if ($LASTEXITCODE -ne 0) {
  Write-Host "::error::Cannot resolve the checkout root for $gitDir"
  exit 1
}
$prefix = @($prefixOutput)[0]
if ($prefix) {
  Write-Host "::error::Refusing to remove a lock from a different checkout: $gitDir is not the checkout root"
  exit 1
}
$expectedRemote = "https://github.com/$env:GITHUB_REPOSITORY"
$remoteOutput = & git -C $workspace.FullName config --local --get remote.origin.url 2>$null
if ($LASTEXITCODE -ne 0) {
  Write-Host "::error::Cannot read the checkout origin for $gitDir"
  exit 1
}
$actualRemote = @($remoteOutput)[0]
if ($actualRemote -ne $expectedRemote -and $actualRemote -ne "$expectedRemote.git") {
  Write-Host "::error::Refusing to remove a lock from a different checkout: $gitDir has origin $actualRemote, expected $expectedRemote"
  exit 1
}
try {
  Remove-Item -LiteralPath $lockFile -Force -ErrorAction Stop
} catch {
  Write-Host "::error::Cannot remove stale git lock ${lockFile}: $($_.Exception.Message)"
  exit 1
}
if ($null -ne (Get-CheckoutItem $lockFile)) {
  Write-Host "::error::Stale git lock remains: $lockFile"
  exit 1
}
