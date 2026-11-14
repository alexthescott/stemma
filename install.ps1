# Installs Stemma on Windows 11 from a published release.
#
#   irm https://github.com/alexthescott/stemma/releases/latest/download/install.ps1 | iex
#   .\install.ps1 [-Version 0.2.0] [-NoStart]
#
# It picks the download for this PC, checks it against the release's SHA256SUMS, unpacks it in a
# new empty folder and runs `stemma install`, which copies the program to
# %LOCALAPPDATA%\Programs\stemma and starts it at every log on. No administrator rights; it never
# touches a store or a folder. Nothing runs until you run this script.
param(
  [string]$Version = "",
  [switch]$NoStart
)
$ErrorActionPreference = "Stop"
$Repo = if ($env:STEMMA_REPO) { $env:STEMMA_REPO } else { "alexthescott/stemma" }

$arch = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") { "windows-aarch64" } else { "windows-x86_64" }
$base = if ($Version) { "https://github.com/$Repo/releases/download/v$($Version.TrimStart('v'))" }
        else { "https://github.com/$Repo/releases/latest/download" }

$work = Join-Path ([IO.Path]::GetTempPath()) ("stemma-" + [Guid]::NewGuid())
New-Item -ItemType Directory $work | Out-Null
try {
  Write-Host "Finding the download for $arch..."
  $sums = Invoke-RestMethod "$base/SHA256SUMS"
  $line = ($sums -split "`n") | Where-Object { $_ -match "  stemma-[0-9]\S*-$arch\.zip\s*$" } | Select-Object -First 1
  if (-not $line) { throw "this release has no download for $arch" }
  $expected, $file = ($line.Trim() -split "\s+", 2)

  Write-Host "Downloading $file..."
  $zip = Join-Path $work $file
  Invoke-WebRequest "$base/$file" -OutFile $zip
  $actual = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
  if ($actual -ne $expected.ToLower()) { throw "the download does not match its checksum; not installing it" }
  Write-Host "Checksum matches."

  $out = Join-Path $work "unpacked"
  Expand-Archive $zip -DestinationPath $out
  $exe = Join-Path $out "stemma\stemma.exe"
  if (-not (Test-Path $exe)) { throw "the download has no program in it" }
  # A file fetched by a script carries no "downloaded from the internet" mark, but a browser's does.
  Unblock-File $exe

  if ($NoStart) { & $exe install --no-load } else { & $exe install }
  if ($LASTEXITCODE -ne 0) { throw "stemma install failed" }
} finally {
  Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
