# Cut a release: set the version, run the checks, commit and tag. Never pushes.
#   ./scripts/release.ps1 0.2.0
# Then: git push origin main v0.2.0
param([Parameter(Mandatory)][ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version)
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot -Parent)

if (git status --porcelain) { throw 'Commit or stash your changes first.' }
if (git tag --list "v$Version") { throw "v$Version already exists." }
if (-not (Select-String -Path CHANGELOG.md -Pattern "^## \[$([regex]::Escape($Version))\]" -Quiet)) {
    throw "Add a '## [$Version]' section to CHANGELOG.md first."
}

# The one place the version lives.
$toml = Get-Content Cargo.toml -Raw
$toml = [regex]::Replace($toml, '(?m)^(version\s*=\s*)"[^"]+"', "`${1}""$Version""", 1)
Set-Content Cargo.toml $toml -NoNewline
(Get-Content CHANGELOG.md -Raw).Replace("## [$Version] - unreleased", "## [$Version] - $(Get-Date -Format yyyy-MM-dd)") | Set-Content CHANGELOG.md -NoNewline
(Get-Content README.md -Raw) -replace 'tag = "v\d+\.\d+\.\d+"', "tag = ""v$Version""" | Set-Content README.md -NoNewline

cargo test --workspace
if ($LASTEXITCODE) { throw 'Tests failed; nothing was committed.' }
cargo clippy --workspace --all-targets -- -D warnings
if ($LASTEXITCODE) { throw 'Clippy failed; nothing was committed.' }

git add -A
# Nothing changes when the files already say $Version (the first release); tag the current commit then.
if (git status --porcelain) {
    git commit -q -m "Release v$Version"
    if ($LASTEXITCODE) { throw 'git commit failed.' }
}
git tag -a "v$Version" -m "v$Version"
if ($LASTEXITCODE) { throw 'git tag failed.' }
"Tagged v$Version. Push with: git push origin main v$Version"
