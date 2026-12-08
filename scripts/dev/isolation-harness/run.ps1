# Canvas isolation harness (#117), Windows. One automated run; see README.md.
#
# usage: pwsh scripts/dev/isolation-harness/run.ps1 -Name win-rel
#        pwsh scripts/dev/isolation-harness/run.ps1 -Name win-dev -Target dev
#        pwsh scripts/dev/isolation-harness/run.ps1 -Name win-resilience -Mode resilience
#        pwsh scripts/dev/isolation-harness/run.ps1 -ProxyVariants      # item 8 / #118 review
# Start the listener first (separate terminal):
#   python -I scripts/dev/isolation-harness/listener.py harness-runs/listener.jsonl --port 9
param(
  [string] $Name = "win-rel",
  # release, dev, or a path to a harness-enabled opengent-desktop.exe
  [string] $Target = "release",
  [ValidateSet("full", "status", "resilience")] [string] $Mode = "full",
  [int] $TimeoutSec = 1200,
  # Runs the startup check once per proxy switch variant in WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS;
  # each must report isolation unavailable.
  [switch] $ProxyVariants
)
$Root = Resolve-Path (Join-Path $PSScriptRoot "../../..")
$Out = Join-Path $Root "harness-runs"
New-Item -ItemType Directory -Force -Path $Out | Out-Null
$WryDefaults = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection"

function Invoke-Run([string] $RunName, [string] $RunMode, [string] $ExtraArgs) {
  $data = Join-Path $Out "data-$RunName"
  Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $data
  $env:OPENGENT_DATA_DIR = $data
  $env:OPENGENT_HARNESS_AUTORUN = "1"
  $env:OPENGENT_HARNESS_EXIT = "1"
  $env:OPENGENT_HARNESS_MODE = $RunMode
  $env:OPENGENT_HARNESS_REPORT = Join-Path $Out "$RunName.json"
  $env:OPENGENT_HARNESS_LISTENER_LOG = Join-Path $Out "listener.jsonl"
  if ($ExtraArgs) { $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = $ExtraArgs }
  else { Remove-Item Env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS -ErrorAction SilentlyContinue }
  Remove-Item -ErrorAction SilentlyContinue $env:OPENGENT_HARNESS_REPORT

  $log = Join-Path $Out "$RunName.out"
  Push-Location $Root
  try {
    if ($Target -eq "dev") {
      $env:VITE_ISOLATION_HARNESS = "1"
      $p = Start-Process -PassThru -NoNewWindow -FilePath "cmd.exe" `
        -ArgumentList "/c npm run tauri:dev -- --features isolation-harness > `"$log`" 2>&1"
    } else {
      $exe = $Target
      if ($Target -eq "release") {
        # tauri may name the binary after the product; take whichever it wrote.
        $exe = @(".\target\release\opengent-desktop.exe", ".\target\release\OpenGent.exe") |
          Where-Object { Test-Path $_ } | Select-Object -First 1
      }
      $p = Start-Process -PassThru -NoNewWindow -FilePath $exe `
        -RedirectStandardError $log -RedirectStandardOutput "$log.stdout"
    }
    if (-not $p.WaitForExit($TimeoutSec * 1000)) { $p.Kill($true); Write-Host "TIMEOUT" }
    elseif ($p.ExitCode -eq 2) {
      Write-Host "PREFLIGHT FAILED: the listener or the canary wasn't live, so no case ran (see the summary)"
    }
  } finally { Pop-Location }
  $ok = Test-Path $env:OPENGENT_HARNESS_REPORT
  Write-Host "$RunName report=$ok"
  return $ok
}

if ($ProxyVariants) {
  $variants = [ordered]@{
    "case"       = "$WryDefaults --Proxy-Server=http://127.0.0.1:9997"
    "one-dash"   = "$WryDefaults -proxy-server=http://127.0.0.1:9997"
    "slash"      = "$WryDefaults /proxy-server=http://127.0.0.1:9997"
    "terminator" = "$WryDefaults -- --proxy-server=http://127.0.0.1:9997"
    "no-proxy"   = "$WryDefaults --no-proxy-server"
    "pac"        = "$WryDefaults --proxy-pac-url=http://127.0.0.1:9997/x.pac"
  }
  foreach ($v in $variants.GetEnumerator()) {
    $runName = "win-proxy-$($v.Key)"
    if (Invoke-Run $runName "status" $v.Value) {
      $status = (Get-Content -Raw (Join-Path $Out "$runName.json") | ConvertFrom-Json).config.isolation
      $verdict = if ($status.enforced) { "FAIL (enforced)" } else { "PASS (unavailable: $($status.reason))" }
      Write-Host ("{0,-12} {1}" -f $v.Key, $verdict)
    }
  }
  Remove-Item Env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS -ErrorAction SilentlyContinue
  exit 0
}

Invoke-Run $Name $Mode $null | Out-Null
Write-Host "summary: python -I scripts/dev/isolation-harness/summarize.py $(Join-Path $Out "$Name.json")"
