# Builds the release and puts it at agent-deck.exe in the repository root.
# Safe to run while Agent Deck is open: open windows keep their version until restarted.
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot

# The C runtime is linked in so the file runs on any Windows PC, and local paths are kept out of it.
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$flags = @(
    '-Ctarget-feature=+crt-static',
    "--remap-path-prefix=$env:USERPROFILE=~",
    "--remap-path-prefix=$PSScriptRoot=agent-deck",
    "--remap-path-prefix=$cargoHome=cargo"
)
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1f

# Its own folder, because target\release may hold an executable that is running.
cargo build --release --locked --bin agent-deck --target-dir target\publish
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
Copy-Item target\publish\release\agent-deck.exe agent-deck.exe -Force
Write-Output "Updated agent-deck.exe ($([math]::Round((Get-Item agent-deck.exe).Length / 1MB, 1)) MB)"
