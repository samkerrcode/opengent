# TEMPORARY (#164): measures Windows PowerShell 5.1 start-up the way sandbox::exec::shell_launch
# launches it (minimal environment; HOME, USERPROFILE, APPDATA, LOCALAPPDATA, TEMP, TMP under a
# per-launch home). Run with PowerShell 7: pwsh -File scripts/dev/ps-launch-bench.ps1
param([int]$Reps = 3, [string]$Root = (Join-Path ([IO.Path]::GetTempPath()) 'ps-launch-bench'))
$ErrorActionPreference = 'Stop'
$ps = "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe"
$cmdExe = "$env:SystemRoot\System32\cmd.exe"
$pass = 'PATH', 'PATHEXT', 'SystemRoot', 'SystemDrive', 'windir', 'ComSpec', 'OS', 'PROCESSOR_ARCHITECTURE',
'NUMBER_OF_PROCESSORS', 'ProgramFiles', 'ProgramFiles(x86)', 'ProgramW6432', 'CommonProgramFiles',
'CommonProgramFiles(x86)', 'CommonProgramW6432', 'ProgramData', 'ALLUSERSPROFILE'
$modulePath = "$env:ProgramFiles\WindowsPowerShell\Modules;$env:SystemRoot\system32\WindowsPowerShell\v1.0\Modules"
$prelude = "`$ProgressPreference = 'SilentlyContinue'`n[Console]::OutputEncoding = [Text.Encoding]::UTF8`n`$OutputEncoding = [Text.Encoding]::UTF8`n"

function New-Home([string]$name) {
  $h = Join-Path $Root $name
  New-Item -ItemType Directory -Force "$h\AppData\Roaming", "$h\AppData\Local", "$h\tmp" | Out-Null
  $h
}

function Start-Launch([string]$hdir, [string]$script, [hashtable]$extra = @{}, [switch]$Cmd) {
  $si = [Diagnostics.ProcessStartInfo]::new($(if ($Cmd) { $cmdExe } else { $ps }))
  $argv = if ($Cmd) { '/d', '/s', '/c', $script } else { '-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-Command', ($prelude + $script) }
  foreach ($a in $argv) { $si.ArgumentList.Add($a) }
  $si.UseShellExecute = $false; $si.RedirectStandardOutput = $true; $si.RedirectStandardError = $true
  $si.WorkingDirectory = $hdir
  $si.Environment.Clear()
  foreach ($n in $pass) { $v = [Environment]::GetEnvironmentVariable($n); if ($v) { $si.Environment[$n] = $v } }
  $si.Environment['PSModulePath'] = $modulePath
  $si.Environment['HOME'] = $hdir; $si.Environment['USERPROFILE'] = $hdir
  $si.Environment['APPDATA'] = "$hdir\AppData\Roaming"; $si.Environment['LOCALAPPDATA'] = "$hdir\AppData\Local"
  $si.Environment['TEMP'] = "$hdir\tmp"; $si.Environment['TMP'] = "$hdir\tmp"
  foreach ($k in $extra.Keys) { $si.Environment[$k] = $extra[$k] }
  $sw = [Diagnostics.Stopwatch]::StartNew()
  $p = [Diagnostics.Process]::Start($si)
  [pscustomobject]@{ P = $p; Sw = $sw; Out = $p.StandardOutput.ReadToEndAsync(); Err = $p.StandardError.ReadToEndAsync() }
}

function Wait-Launch($r) {
  $r.P.WaitForExit(); $r.Sw.Stop()
  $err = ($r.Err.Result -replace '\s+', ' ').Trim()
  if ($r.P.ExitCode -ne 0 -and $err -and $err -notmatch 'no-such-command-xyz') { Write-Host "    exit $($r.P.ExitCode): $($err.Substring(0, [Math]::Min(200, $err.Length)))" }
  [math]::Round($r.Sw.Elapsed.TotalSeconds, 2)
}

function Measure-Case([string]$label, [string]$homes, [string]$script, [int]$parallel = 1, [hashtable]$extra = @{}, [switch]$Cmd) {
  $times = @()
  for ($i = 0; $i -lt $Reps; $i++) {
    $runs = 1..$parallel | ForEach-Object {
      $h = if ($homes -eq 'fresh') { New-Home ("f-" + [guid]::NewGuid()) } else { New-Home "$homes-$_" }
      Start-Launch $h $script $extra -Cmd:$Cmd
    }
    $times += ($runs | ForEach-Object { Wait-Launch $_ })
  }
  $sorted = $times | Sort-Object
  "{0,-58} median {1,6}s  all: {2}" -f $label, $sorted[[int][math]::Floor(($sorted.Count - 1) / 2)], ($times -join ' ')
}

function Show-Modules {
  foreach ($d in $modulePath -split ';') {
    $m = @(Get-ChildItem $d -Directory -ErrorAction SilentlyContinue)
    "{0}: {1} modules, {2:N0} MB" -f $d, $m.Count, ((Get-ChildItem $d -Recurse -File -ErrorAction SilentlyContinue | Measure-Object Length -Sum).Sum / 1MB)
  }
}

function Invoke-Suite([string]$tag) {
  Remove-Item -Recurse -Force $Root -ErrorAction SilentlyContinue
  "### $tag"
  Measure-Case 'cmd.exe /c exit 0, fresh home'                  'fresh' 'exit 0' -Cmd
  Measure-Case 'ps: prelude only (`$null = 1), fresh home'       'fresh' '$null = 1'
  Measure-Case 'ps: prelude only, same home'                     'same'  '$null = 1'
  Measure-Case 'ps: Write-Output, fresh home'                    'fresh' 'Write-Output hi'
  Measure-Case 'ps: Write-Output, same home (1st cold)'          'same'  'Write-Output hi'
  Measure-Case 'ps: Get-ChildItem Env:, fresh home'              'fresh' 'Get-ChildItem Env: | ForEach-Object { $_.Name } | Out-Null'
  Measure-Case 'ps: unknown command, fresh home'                 'fresh' 'no-such-command-xyz'
  Measure-Case 'ps: unknown command, same home'                  'same'  'no-such-command-xyz'
  Measure-Case 'ps: Write-Output, fresh home, x4 parallel'       'fresh' 'Write-Output hi' 4
  Measure-Case 'ps: Write-Output, same homes, x4 parallel'       'samep' 'Write-Output hi' 4
  Measure-Case 'ps: prelude only, fresh home, x4 parallel'       'fresh' '$null = 1' 4
  $shared = New-Home 'shared'
  Measure-Case 'ps: Write-Output, fresh home, shared PSModuleAnalysisCachePath' 'fresh' 'Write-Output hi' 1 @{ PSModuleAnalysisCachePath = "$shared\cache" }
  Measure-Case 'ps: Write-Output, only system32 modules on PSModulePath' 'fresh' 'Write-Output hi' 1 @{ PSModulePath = "$env:SystemRoot\system32\WindowsPowerShell\v1.0\Modules" }
}

"PowerShell 5.1 at $ps; $([Environment]::ProcessorCount) logical CPUs"
Show-Modules
$mp = Get-MpComputerStatus -ErrorAction SilentlyContinue
if ($mp) { "Defender real-time protection: $($mp.RealTimeProtectionEnabled); AM running mode: $($mp.AMRunningMode)" }

Invoke-Suite 'as the runner comes'
Invoke-Suite 'second pass (everything warm)'

if ($mp -and $mp.RealTimeProtectionEnabled -and $env:GITHUB_ACTIONS) {
  # Measuring Defender's share only (finding 4): never on a developer machine.
  Add-MpPreference -ExclusionPath $Root
  Invoke-Suite 'Defender exclusion for the bench homes'
  Add-MpPreference -ExclusionProcess $ps, $cmdExe
  Invoke-Suite '+ Defender process exclusion for powershell.exe and cmd.exe'
}
