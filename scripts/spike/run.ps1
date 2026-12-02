# Spike #54 runner (Windows). Throwaway.
# usage: pwsh scripts/spike/run.ps1 -Name win-dev-log -Guard log -Mode dev
#        pwsh scripts/spike/run.ps1 -Name win-rel-enforce -Guard enforce -Mode release
# Start the listener first (separate terminal):
#   python -I scripts/spike/listener.py spike-runs/listener.jsonl
param(
  [Parameter(Mandatory)] [string] $Name,
  [ValidateSet("log", "enforce")] [string] $Guard = "log",
  [ValidateSet("dev", "release")] [string] $Mode = "dev",
  [int] $TimeoutSec = 900,
  # Release binary by default. A production-mode debug build (embedded frontend, CSP header,
  # is_dev() false) works too: target\spike-prod\debug\opengent-desktop.exe
  [string] $Exe = ".\target\release\opengent-desktop.exe"
)
$Root = Resolve-Path (Join-Path $PSScriptRoot "../..")
$Out = Join-Path $Root "spike-runs"
New-Item -ItemType Directory -Force -Path (Join-Path $Out "data") | Out-Null

$env:OPENGENT_DATA_DIR = Join-Path $Out "data"
$env:SPIKE_AUTORUN = "1"
$env:SPIKE_EXIT = "1"
$env:SPIKE_NAV_GUARD = $Guard
$env:SPIKE_REPORT = Join-Path $Out "$Name.json"
$env:SPIKE_LISTENER_LOG = Join-Path $Out "listener.jsonl"
Remove-Item -ErrorAction SilentlyContinue $env:SPIKE_REPORT

Push-Location $Root
try {
  $log = Join-Path $Out "$Name.out"
  if ($Mode -eq "dev") {
    $p = Start-Process -PassThru -NoNewWindow -FilePath "cmd.exe" `
      -ArgumentList "/c npm run tauri:dev > `"$log`" 2>&1"
  } else {
    $p = Start-Process -PassThru -NoNewWindow -FilePath $Exe `
      -RedirectStandardError $log -RedirectStandardOutput "$log.stdout"
  }
  if (-not $p.WaitForExit($TimeoutSec * 1000)) { $p.Kill($true); Write-Host "TIMEOUT" }
} finally { Pop-Location }

$ok = Test-Path $env:SPIKE_REPORT
Write-Host "report=$ok"
Write-Host "summary: python -I scripts/spike/summarize.py $($env:SPIKE_REPORT)"
