$version = node -p "require('./npm/package.json').version"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
$env:Path = "$env:WINDIR\System32;$env:Path"
node scripts/stage-web.mjs staging/release-web $version $env:GITHUB_SHA
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
$notices = tar.exe -xOzf "staging/release-web/dimcode-web-$version.tar.gz" dimcode-web/web/THIRD-PARTY-NOTICES.txt
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
foreach ($package in 'react', 'react-dom', '@heroui/react', '@tanstack/react-virtual') {
  $entry = $notices -cmatch "^${package}@"
  if (-not $entry) { throw "Missing third-party notice for $package" }
  Write-Output $entry
}
