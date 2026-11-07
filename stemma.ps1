<#
.SYNOPSIS
  Build, start and stop the Stemma server on Windows (the PowerShell twin of stemma.sh).

.DESCRIPTION
  Commands:
    build      Build the release binary (cargo build --release)
    start      Start the server in the background (builds first if needed)
    stop       Stop the server
    restart    Stop, then start
    status     Show whether the server is running
    logs       Follow the server log

  Client commands (run on the computer that owns the folders), passed straight to 'stemma':
    login logout whoami projects (alias: ls) link unlink links sync purge watch service

  Node commands (run on the computer that holds the data; set STEMMA_DATA_DIR), passed straight to 'stemma':
    project verify gc backup user

  Anything after 'start' / 'restart' is passed to 'stemma serve', e.g.
    .\stemma.ps1 start --bind 127.0.0.1:9000

  To start the server at every log on instead, use:  stemma service install serve

  Environment:
    STEMMA_DATA_DIR   Data directory (or set data_dir in %APPDATA%\stemma\config.toml)
#>
$ErrorActionPreference = 'Stop'

$Root    = $PSScriptRoot
$Bin     = Join-Path $Root 'target\release\stemma.exe'
$PidFile = Join-Path $Root 'target\stemma.pid'
$LogFile = Join-Path $Root 'target\stemma.log'
$ErrFile = Join-Path $Root 'target\stemma.err.log'

function Get-Running {
    if (-not (Test-Path $PidFile)) { return $null }
    $id = [int](Get-Content $PidFile -Raw)
    $p = Get-Process -Id $id -ErrorAction SilentlyContinue
    if ($p -and $p.ProcessName -eq 'stemma') { return $p }
    return $null
}

function Invoke-Build {
    Push-Location $Root
    try { cargo build --release; if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE } }
    finally { Pop-Location }
}

function Start-Stemma([string[]]$ServeArgs) {
    $p = Get-Running
    if ($p) { Write-Output "Already running (pid $($p.Id))."; return }
    if (-not (Test-Path $Bin)) { Invoke-Build }
    New-Item -ItemType Directory -Force (Join-Path $Root 'target') | Out-Null
    $argList = @('serve') + $ServeArgs
    $p = Start-Process -FilePath $Bin -ArgumentList $argList -WindowStyle Hidden -PassThru `
        -RedirectStandardOutput $LogFile -RedirectStandardError $ErrFile
    Set-Content -Path $PidFile -Value $p.Id -Encoding ascii
    Start-Sleep -Seconds 1
    if (Get-Running) {
        Write-Output "Started (pid $($p.Id)). Log: $LogFile (errors: $ErrFile)"
    } else {
        Remove-Item $PidFile -ErrorAction SilentlyContinue
        Write-Error ("Failed to start. Last log lines:`n" + ((Get-Content $ErrFile -Tail 15 -ErrorAction SilentlyContinue) -join "`n"))
    }
}

function Stop-Stemma {
    $p = Get-Running
    if (-not $p) { Remove-Item $PidFile -ErrorAction SilentlyContinue; Write-Output 'Not running.'; return }
    # No console to send Ctrl+C to a hidden process, so this ends it. Stemma's writes are atomic
    # (temp file, fsync, rename), so stopping it at any moment leaves the store consistent.
    Stop-Process -Id $p.Id
    if (-not $p.WaitForExit(10000)) { Write-Error "Still running after 10s (pid $($p.Id))." }
    Remove-Item $PidFile -ErrorAction SilentlyContinue
    Write-Output 'Stopped.'
}

$cmd  = if ($args.Count -gt 0) { [string]$args[0] } else { '' }
# Assigned, not returned from an `if`: PowerShell would unroll a one-element array to a plain
# string, and splatting a string passes its characters one by one.
[string[]]$rest = @()
if ($args.Count -gt 1) { $rest = $args[1..($args.Count - 1)] }

$passThrough = 'login','logout','whoami','projects','link','unlink','links','sync','purge','watch',
               'service','project','verify','gc','backup','user'

switch ($cmd) {
    { $_ -in '', '-h', '--help', 'help' } { Get-Help $PSCommandPath -Detailed; break }
    'build'   { Invoke-Build; break }
    'start'   { Start-Stemma $rest; break }
    'stop'    { Stop-Stemma; break }
    'restart' { Stop-Stemma; Start-Stemma $rest; break }
    'status'  { if ($p = Get-Running) { "Running (pid $($p.Id))." } else { 'Not running.'; exit 1 }; break }
    'logs'    { Get-Content $LogFile, $ErrFile -Tail 50 -Wait; break }
    'ls'      { if (-not (Test-Path $Bin)) { Invoke-Build }; & $Bin projects @rest; exit $LASTEXITCODE }
    { $_ -in $passThrough } {
        if (-not (Test-Path $Bin)) { Invoke-Build }
        & $Bin $cmd @rest; exit $LASTEXITCODE
    }
    default { Write-Error "Unknown command: $cmd (try: .\stemma.ps1 help)"; exit 2 }
}
