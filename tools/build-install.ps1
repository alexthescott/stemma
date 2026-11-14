# Builds Stemma from this folder and installs it (Windows 11). Use it when there is no download for your
# PC, or when you would rather build what you run.
#
#   .\tools\build-install.ps1 [-Yes] [-NoStart]
#
# Needs Rust and Microsoft's C++ build tools. If either is missing, the script says what to run
# (winget, one administrator prompt for the build tools) and, with your OK (or -Yes), runs it.
# Then it builds and runs `stemma install` from the new build.
param([switch]$Yes, [switch]$NoStart)
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")

function Ask($text) {
  if ($Yes) { return $true }
  return ((Read-Host "$text [y/N]") -match "^[Yy]")
}
function HasCargo { [bool](Get-Command cargo -ErrorAction SilentlyContinue) }
$env:Path += ";$env:USERPROFILE\.cargo\bin"

if (-not (HasCargo)) {
  Write-Host "Rust is not installed. It is the program that turns Stemma's source into an app."
  if (-not (Ask "Install the C++ build tools and Rust with winget now? (one administrator prompt)")) {
    Write-Host "Stopped. Install Rust from https://rustup.rs, then run this again."; exit 1
  }
  winget install -e --id Microsoft.VisualStudio.2022.BuildTools --override "--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
  winget install -e --id Rustlang.Rustup
  $env:Path += ";$env:USERPROFILE\.cargo\bin"
  if (-not (HasCargo)) { throw "Rust is installed but not found yet: open a new terminal and run this again." }
}

cargo build --release --locked
if ($LASTEXITCODE -ne 0) { throw "the build failed" }
$exe = "target\release\stemma.exe"
if ($NoStart) { & $exe install --no-load } else { & $exe install }
