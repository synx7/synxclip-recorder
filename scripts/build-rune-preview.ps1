# Test a private copy of pinned Rune. The installed app, lockfile and Cargo cache are unchanged.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$rev = '947f29f1830b3cbe9ac3ce450c071ee974880bd3'
$homeDir = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$cache = Get-ChildItem (Join-Path $homeDir 'git\checkouts\rune-*\947f29f') -Directory |
    Where-Object { (git -C $_.FullName rev-parse HEAD) -eq $rev } | Select-Object -First 1
if (!$cache) { throw 'Run cargo fetch --locked first' }
$base = Join-Path $root 'target\rune-preview'
$work = New-Item -ItemType Directory -Path (Join-Path $base ([guid]::NewGuid().ToString('N'))) -Force
$archive = Join-Path $work.FullName 'source.tar'
$source = New-Item -ItemType Directory -Path (Join-Path $work.FullName 'source')
git -C $cache.FullName archive --format=tar --output=$archive $rev
if ($LASTEXITCODE) { throw 'Rune archive failed' }
tar.exe -xf $archive -C $source.FullName
if ($LASTEXITCODE) { throw 'Rune extraction failed' }
Remove-Item -LiteralPath $archive
Push-Location $source.FullName
try {
    git apply --no-index (Join-Path $PSScriptRoot 'rune-release-device.diff')
    if ($LASTEXITCODE) { throw 'Rune patch failed' }
} finally { Pop-Location }
foreach ($item in 'assets','native','src','examples','Cargo.toml','Cargo.lock','build.rs') {
    Copy-Item -LiteralPath (Join-Path $root $item) -Destination $work.FullName -Recurse
}
Push-Location $work.FullName
try {
    $manifest = [IO.File]::ReadAllText((Join-Path $work.FullName 'Cargo.toml'))
    $git = 'git = "https://github.com/anomalyco/rune", rev = "' + $rev + '"'
    if (!$manifest.Contains($git)) { throw 'Unexpected Rune dependency' }
    [IO.File]::WriteAllText((Join-Path $work.FullName 'Cargo.toml'), $manifest.Replace($git, 'path = "source/crates/rune"'))
    cargo build --offline --release --quiet --target-dir $base
    if ($LASTEXITCODE) { throw 'Preview build failed' }
    Write-Output (Join-Path $base 'release\synxclip.exe')
} finally { Pop-Location }
