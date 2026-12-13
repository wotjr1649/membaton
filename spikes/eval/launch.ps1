# Launcher for the handoff evaluation (spikes/eval). It is the only code that starts Claude Code, so the evaluation host alone
# inherits the user's existing subscription login; the Python driver, the test daemon, Codex, git and cargo never do.
#   tether --timeout <SEC> --log <file> -- pwsh -NoProfile -File spikes/eval/launch.ps1 run <eval.py run options>
#   ... run <options> -Check      validates the options, the trusted claude.exe and its version metadata (the file is not run), then stops
# Synthetic checks (no Claude, Codex, daemon or network): pwsh -NoProfile -File spikes/eval/launch-selftest.ps1
# Chain: this launcher (inherits the login) -> a driver child that deletes the login variable in its own process and runs
# 'python -I eval.py run <validated options>' (stdin/stdout are the protocol pipe, stderr is the log) -> per Claude request a
# temporary turn child that sets the isolated environment and starts the trusted claude.exe. No code reads, copies, prints or
# stores the variable's value. Requests are fixed JSON lines; the argv is built here from validated fields. -Driver and -Turn
# are internal modes of this launcher's own children (they need its nonce); the self-test has its own stand-ins in its own file.
# Output: fixed enums, booleans and exit codes only; raw child output, errors and environment values are never echoed.
[CmdletBinding(PositionalBinding = $false)]   # without this PowerShell binds the leading words of the run options to -Nonce, -B64, ...
param([switch]$Driver, [switch]$Turn, [switch]$Check, [string]$Nonce, [string]$B64, [string]$ClaudeVersion, [Parameter(ValueFromRemainingArguments)][string[]]$Rest)
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\launch-lib.ps1"
function Write-Status($s, $code) { "mode=run status=$s"; exit $code }
$guid = '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'

if ($Driver) {   # internal: only 'python -I eval.py run <validated options>', the login deleted first
  if ($Nonce -cnotmatch $guid -or $ClaudeVersion -cnotmatch '^\d+\.\d+\.\d+(\.\d+)?$') { exit 2 }
  $opts = ConvertFrom-Payload $B64
  if ($null -eq $opts) { exit 2 }
  exit (Start-PythonDriver (New-DriverPyArgs $opts $ClaudeVersion $Nonce))
}
if ($Turn) {     # internal: one request of the launcher that started it
  if ($Nonce -cnotmatch $guid) { exit 2 }
  $h = Get-Hooks; $cfg = Get-Config   # resolved before the isolated environment replaces USERPROFILE
  [Console]::Out.WriteLine((Invoke-TurnMode $Nonce $cfg $h)); exit 0
}
$evalArgs = if ($Rest.Count -gt 1) { @($Rest[1..($Rest.Count - 1)]) } else { @() }
if ($Rest.Count -lt 1 -or $Rest[0] -cne 'run' -or -not (Test-EvalArgs $evalArgs)) { Write-Status 'bad_args' 2 }
$h = Get-Hooks
if (-not (Test-TrustedExe $h.Exe $h.Trusted $h.Banned)) { Write-Status 'launch_untrusted' 2 }
$v = Get-SupportedVersion $h.Exe $h.VersionOf
if (-not $v) { Write-Status 'version_unproven' 2 }
if ($Check) { Write-Status 'ok' 0 }
$nonce = [guid]::NewGuid().ToString(); $self = @('-NoProfile', '-NonInteractive', '-File', $PSCommandPath)
$payload = ConvertTo-Payload $evalArgs
exit (Invoke-Outer ($self + @('-Driver', '-Nonce', $nonce, '-ClaudeVersion', $v, '-B64', $payload)) ($self + @('-Turn', '-Nonce', $nonce)) $nonce $v)
