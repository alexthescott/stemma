# Builds the Windows setup program on this computer: stemma-<version>-windows-<arch>-setup.exe.
# The same script runs in .github/workflows/release.yml. Full steps and what to check: docs/windows.md.
#
#   packaging\windows\make-installer.ps1 -FfmpegDir C:\ffmpeg-lgpl          # build, stage, package
#   packaging\windows\make-installer.ps1 -Payload dist\stemma -Version 0.0.1   # package a folder you made
#
# -FfmpegDir holds ffmpeg.exe, ffprobe.exe and LICENSE.ffmpeg.txt (a release uses the LGPL build from
# packaging/ffmpeg/build.sh; any ffmpeg does for a try-out, but do not hand out a GPL one).
# Needs Inno Setup 6 or 7 (`winget install JRSoftware.InnoSetup`) and, unless -Payload is given, Rust.
param(
  [string]$Version = "",
  [ValidateSet("x86_64", "aarch64")][string]$Arch = "",
  [string]$FfmpegDir = "",
  [string]$Payload = "",
  [string]$OutDir = "dist"
)
$ErrorActionPreference = "Stop"
$root = Resolve-Path (Join-Path $PSScriptRoot "..\..")
Set-Location $root

if (-not $Version) {
  $Version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"' | Select-Object -First 1).Matches[0].Groups[1].Value
}
if (-not $Arch) { $Arch = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") { "aarch64" } else { "x86_64" } }

# Inno Setup: on PATH, per machine, or per person.
$iscc = (Get-Command iscc -ErrorAction SilentlyContinue).Source
if (-not $iscc) {
  $dirs = @("${env:ProgramFiles(x86)}\Inno Setup 6", "$env:ProgramFiles\Inno Setup 6", "${env:ProgramFiles(x86)}\Inno Setup 7",
            "$env:ProgramFiles\Inno Setup 7", "$env:LOCALAPPDATA\Programs\Inno Setup 6", "$env:LOCALAPPDATA\Programs\Inno Setup 7")
  $iscc = $dirs | ForEach-Object { Join-Path $_ "ISCC.exe" } | Where-Object { Test-Path $_ } | Select-Object -First 1
}
if (-not $iscc) { throw "Inno Setup is not installed. Run: winget install JRSoftware.InnoSetup" }

if ($Payload) {
  $Payload = (Resolve-Path $Payload).Path
} else {
  if (-not $FfmpegDir) { throw "Give -FfmpegDir (a folder with ffmpeg.exe and ffprobe.exe), or -Payload." }
  $triple = if ($Arch -eq "aarch64") { "aarch64-pc-windows-msvc" } else { "x86_64-pc-windows-msvc" }
  rustup target add $triple
  cargo build --release --locked --target $triple
  if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }

  $Payload = Join-Path $root "dist\stemma"
  Remove-Item $Payload -Recurse -Force -ErrorAction SilentlyContinue
  New-Item -ItemType Directory $Payload -Force | Out-Null
  Copy-Item "target\$triple\release\stemma.exe" $Payload
  Copy-Item (Join-Path $FfmpegDir "ffmpeg.exe"), (Join-Path $FfmpegDir "ffprobe.exe") $Payload
  $ffl = Join-Path $FfmpegDir "LICENSE.ffmpeg.txt"
  if (Test-Path $ffl) { Copy-Item $ffl $Payload }
  Copy-Item LICENSE (Join-Path $Payload "LICENSE.txt")
  Copy-Item README.md $Payload
  $third = "dist\THIRD_PARTY_LICENSES.txt"   # from `cargo about`; the release workflow makes it
  if (Test-Path $third) { Copy-Item $third $Payload }
}
foreach ($f in "stemma.exe", "ffmpeg.exe", "ffprobe.exe", "LICENSE.txt") {
  if (-not (Test-Path (Join-Path $Payload $f))) { throw "$Payload has no $f" }
}

New-Item -ItemType Directory $OutDir -Force | Out-Null
$OutDir = (Resolve-Path $OutDir).Path
& $iscc /Q "/DAppVersion=$Version" "/DArch=$Arch" "/DPayload=$Payload" "/DOutDir=$OutDir" packaging\windows\stemma.iss
if ($LASTEXITCODE -ne 0) { throw "Inno Setup failed" }

$setup = Join-Path $OutDir "stemma-$Version-windows-$Arch-setup.exe"
$hash = (Get-FileHash $setup -Algorithm SHA256).Hash.ToLower()
"{0:N1} MB  {1}" -f ((Get-Item $setup).Length / 1MB), $setup
"sha256 $hash"
