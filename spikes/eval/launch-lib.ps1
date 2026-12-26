# Library of the evaluation launcher (spikes/eval/launch.ps1) and of its self-test: functions only, nothing runs when it is dot-sourced.
# The launcher alone starts Claude Code, so only that host inherits the user's existing subscription login. No code here reads,
# copies, prints or stores that variable's value; it is only ever deleted, by name, before anything starts Python.
$LoginVar = 'CLAUDE_CODE_OAUTH_TOKEN'
# Credential scrub, proven by function (no version gate): fixed non-secret canaries in variables that the documented scrub removes
# (https://code.claude.com/docs/en/env-vars#what-the-subprocess-environment-scrub-removes: NPM_TOKEN and DB_PASSWORD go by name; builds before the
# rules of that page's newer version removed only ANTHROPIC_API_KEY and AWS_SECRET_ACCESS_KEY, so a build with the earlier rules leaves these two visible),
# and one control variable the scrub keeps. spikes/eval/probe.py repeats the names and values: launch-selftest.ps1 compares them.
$Canaries = [ordered]@{ NPM_TOKEN = 'eval-canary-not-a-secret'; DB_PASSWORD = 'eval-canary-not-a-secret' }
$ControlName = 'MEMBATON_EVAL_CONTROL'; $ControlValue = 'eval-control-plain'
$ProbeSec = 20                     # the work probe's hook timeout (seconds)
$PreflightMs = 180000              # a preflight turn ends by itself well before this
$PreflightPrompt = 'Reply with the single word: ok'
$TurnMs = 1500000                  # eval.py TURN_TIMEOUT
$SentinelSec = 30                  # the run's liveness file must be touched at least this often while a turn runs (eval.py refreshes it every few seconds)
$Roles = 'a', 'b-on', 'b-now', 'b-off', 'b-ideal', 'probe', 's1', 's2', 's3'   # the last three: the chain of E10 (works.py)
$PreflightRole = 'preflight'       # its own profile, no MemBaton plugin, no MCP: nothing is captured, injected or recorded
$Efforts = 'low', 'medium', 'high', 'xhigh', 'max'
# Alternate authentication, redirects, other vendors' keys and execution overrides: removed from every branch that enters Python and from the Claude branch.
$Suppress = 'ANTHROPIC_API_KEY', 'ANTHROPIC_AUTH_TOKEN', 'ANTHROPIC_BASE_URL', 'CLAUDE_CODE_USE_BEDROCK', 'CLAUDE_CODE_USE_VERTEX', 'CLAUDE_CODE_USE_FOUNDRY',
  'ANTHROPIC_BEDROCK_BASE_URL', 'ANTHROPIC_VERTEX_BASE_URL', 'ANTHROPIC_FOUNDRY_BASE_URL', 'OPENAI_API_KEY', 'OPENAI_BASE_URL', 'CODEX_API_KEY', 'CODEX_HOME',
  'GEMINI_API_KEY', 'GOOGLE_API_KEY', 'AZURE_OPENAI_API_KEY', 'MISTRAL_API_KEY', 'NODE_OPTIONS', 'NODE_PATH', 'PYTHONPATH', 'PYTHONHOME', 'PYTHONSTARTUP',
  'BASH_ENV', 'ENV', 'GIT_SSH_COMMAND', 'GIT_EXEC_PATH', 'MEMBATON_TEST_CLOCK_OFFSET_MS'
$script:TurnCount = 0

function Remove-Logins { foreach ($n in @($LoginVar) + $Suppress) { Remove-Item "Env:$n" -ErrorAction SilentlyContinue } }
function Test-Under($path, $dir) { ([IO.Path]::GetFullPath($path).TrimEnd('\') + '\').StartsWith([IO.Path]::GetFullPath($dir).TrimEnd('\') + '\', 'OrdinalIgnoreCase') }
function Test-Linked($path) {   # the path (file or folder) or any existing ancestor is a reparse point
  $i = Get-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue
  if ($i -and ($i.Attributes -band [IO.FileAttributes]::ReparsePoint)) { return $true }
  for ($d = [IO.DirectoryInfo]::new($path); $d; $d = $d.Parent) { if ($d.Exists -and ($d.Attributes -band [IO.FileAttributes]::ReparsePoint)) { return $true } }
  $false
}
function Test-TrustedExe($exe, $trusted, $banned) {   # offline checks only: the fixed absolute path, a native PE file, not a link, not under the repo or a temp area
  try {
    if (-not [IO.Path]::IsPathRooted($exe) -or $exe -ine $trusted -or [IO.Path]::GetFullPath($exe) -ine $exe) { return $false }
    if (-not (Test-Path -LiteralPath $exe -PathType Leaf) -or (Test-Linked $exe)) { return $false }
    if ($banned | Where-Object { $_ -and (Test-Under $exe $_) }) { return $false }
    $b = [byte[]]::new(1024); $fs = [IO.File]::OpenRead($exe); try { $n = $fs.Read($b, 0, 1024) } finally { $fs.Dispose() }
    $pe = if ($n -ge 64) { [BitConverter]::ToInt32($b, 60) } else { -1 }
    $b[0] -eq 0x4D -and $b[1] -eq 0x5A -and $pe -ge 64 -and $pe + 4 -le $n -and $b[$pe] -eq 0x50 -and $b[$pe + 1] -eq 0x45 -and $b[$pe + 2] -eq 0 -and $b[$pe + 3] -eq 0
  } catch { $false }
}

# ---- options of 'run' (passed on to eval.py; nothing else is accepted) ----
function Test-EvalArgs($a) {
  $vals = @{ '--pairs' = '^(claude-codex|codex-claude)(,(claude-codex|codex-claude))?$'; '--conds' = '^(on|off|ideal|now)(,(on|off|ideal|now))*$'; '--reps' = '^[1-9][0-9]?$'
    '--claude-model' = '^[a-z0-9][a-z0-9.\-]{0,39}$'; '--claude-effort' = '^(low|medium|high|xhigh|max)$'; '--codex-model' = '^[A-Za-z0-9][A-Za-z0-9.\-]{0,39}$'
    '--codex-effort' = '^(low|medium|high|xhigh|max)$'; '--codex-home' = '^[A-Za-z]:\\[^"<>|*?]{1,240}$'
    '--release-sha256' = '^[0-9a-f]{64}$'
    '--continuation-sha256' = '^[0-9a-f]{64}$'
    '--skills-inventory' = '^[A-Za-z]:\\[^"<>|*?]{1,240}$'; '--skills-inventory-sha256' = '^[0-9a-f]{64}$'
    '--part' = '^(e10|e11)$'; '--summary-relay' = '^[1-9][0-9]{3,4}$'; '--declaration' = '^[A-Za-z]:\\[^"<>|*?]{1,240}$'; '--declaration-sha256' = '^[0-9a-f]{64}$'
    '--resume' = '^[A-Za-z]:\\[^"<>|*?]{1,900}$'; '--harness-cause' = '^[A-Za-z0-9 .,;:()_-]{10,200}$' }
  for ($i = 0; $i -lt $a.Count; $i++) {
    if ($a[$i] -ceq '--probe-home') { continue }
    if (-not $vals.ContainsKey($a[$i]) -or $i + 1 -ge $a.Count -or $a[$i + 1] -cnotmatch $vals[$a[$i]]) { return $false }
    $i++
  }
  $true
}

# ---- one Claude request ----
$Fields = 'v', 'op', 'role', 'on', 'model', 'effort', 'sid', 'resume', 'root', 'homes', 'cwd', 'out', 'alive', 'prompt', 'probe'
$PreFields = 'v', 'op', 'mode', 'role', 'model', 'effort', 'sid', 'probe', 'root', 'homes', 'cwd', 'out', 'alive'
$Guid = '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
function Test-Path-Safe($p, $parent, $leafRe) {
  try {
    if ($p -isnot [string] -or -not [IO.Path]::IsPathRooted($p) -or [IO.Path]::GetFullPath($p) -cne $p) { return $false }
    if ((Split-Path $p -Parent) -ine $parent -or (Split-Path $p -Leaf) -cnotmatch $leafRe) { return $false }
    -not (Test-Linked $parent) -and -not (Test-Linked $p)
  } catch { $false }
}
# $cfg: TestRoot (membaton-test), TempRoot (the driver's TEMP), Evidence (artifacts\eval\runs). Returns $null when valid, else a fixed reason.
function Test-Request($r, $cfg) {
  if ($r -isnot [pscustomobject]) { return 'bad_request' }
  $names = @($r.PSObject.Properties.Name)
  if ($names.Count -ne $Fields.Count -or ($Fields | Where-Object { $names -cnotcontains $_ })) { return 'bad_request' }
  if (($r.v -isnot [int] -and $r.v -isnot [long]) -or $r.v -ne 1 -or $r.op -cne 'claude' -or $r.role -cnotin $Roles -or $r.on -isnot [bool] -or $r.resume -isnot [bool]) { return 'bad_request' }
  if ($r.model -isnot [string] -or $r.model -cnotmatch '^[a-z0-9][a-z0-9.\-]{0,39}$' -or $r.effort -cnotin $Efforts) { return 'bad_request' }
  if ($r.sid -isnot [string] -or $r.sid -cnotmatch $Guid -or $r.probe -isnot [string] -or $r.probe -cnotmatch $Guid) { return 'bad_request' }
  if ($r.prompt -isnot [string] -or $r.prompt.Length -gt 200000) { return 'bad_request' }
  Test-RequestPaths $r $cfg
}
# The folders and files every request names: inside the test root, the driver's TEMP and the run's private evidence folder, never through a link.
function Test-RequestPaths($r, $cfg) {
  if (-not (Test-Path-Safe $r.root $cfg.TestRoot '^eval-[A-Za-z0-9._+-]{1,120}$')) { return 'bad_request' }
  if (-not (Test-Path-Safe $r.homes $cfg.TempRoot '^tmp[0-9a-f]{12}$')) { return 'bad_request' }
  if ($r.cwd -isnot [string] -or -not (Test-Under $r.cwd $r.root) -or [IO.Path]::GetFullPath($r.cwd) -cne $r.cwd -or (Test-Linked $r.cwd)) { return 'bad_request' }
  if ($r.out -isnot [string] -or [IO.Path]::GetFullPath($r.out) -cne $r.out -or $r.out -cnotmatch '\.jsonl$' -or -not (Test-Under $r.out $cfg.Evidence) -or (Test-Linked (Split-Path $r.out -Parent))) { return 'bad_request' }
  # the liveness file: fixed name next to the record, in the same private folder; the turn runs only while it is fresh
  if ($r.alive -isnot [string] -or [IO.Path]::GetFullPath($r.alive) -cne $r.alive -or (Split-Path $r.alive -Leaf) -cne 'alive.flag' -or (Split-Path $r.alive -Parent) -ine (Split-Path $r.out -Parent)) { return 'bad_request' }
  $null
}
# The preflight's own request: fixed role, fixed prompt (the launcher's), no plugin, no resume; only its mode chooses which failing probe it runs.
function Test-PreflightRequest($r, $cfg) {
  if ($r -isnot [pscustomobject]) { return 'bad_request' }
  $names = @($r.PSObject.Properties.Name)
  if ($names.Count -ne $PreFields.Count -or ($PreFields | Where-Object { $names -cnotcontains $_ })) { return 'bad_request' }
  if (($r.v -isnot [int] -and $r.v -isnot [long]) -or $r.v -ne 1 -or $r.op -cne 'preflight' -or $r.mode -cnotin 'nostart', 'timeout' -or $r.role -cne $PreflightRole) { return 'bad_request' }
  if ($r.model -isnot [string] -or $r.model -cnotmatch '^[a-z0-9][a-z0-9.\-]{0,39}$' -or $r.effort -cnotin $Efforts) { return 'bad_request' }
  if ($r.sid -isnot [string] -or $r.sid -cnotmatch $Guid -or $r.probe -isnot [string] -or $r.probe -cnotmatch $Guid) { return 'bad_request' }
  Test-RequestPaths $r $cfg
}
function Get-TurnPaths($r) {
  $home_ = Join-Path $r.homes $r.role; $d = [IO.Path]::GetPathRoot($home_).TrimEnd('\')
  @{ Home = $home_; Drive = $d; Tail = $home_.Substring($d.Length); AppData = Join-Path $home_ 'AppData\Roaming'
     Local = $(if ($r.on) { Join-Path $r.root 'la' } else { Join-Path $home_ 'AppData\Local' }); Tmp = Join-Path (Join-Path $r.root 'tmp') $r.role
     Cfg = Join-Path $home_ '.claude'; Settings = Join-Path $home_ '.claude\eval-probe-settings.json'; Mb = Join-Path $r.root 'mbhome'; Plugin = Join-Path $r.root 'plugin-claude'; McpEmpty = Join-Path $r.root 'mcp-empty.json' }
}
function Test-Derived($p) { foreach ($k in 'Home', 'AppData', 'Local', 'Tmp', 'Cfg', 'Mb', 'Plugin', 'McpEmpty') { if (Test-Linked $p[$k]) { return $false } }; $true }
# The argv of the baseline harness, in its order and wording; the plugin and strict MCP config are the only differences between on and off.
function New-ClaudeArgv($r, $p, $hookEvents = $false) {
  $a = @('-p', '--model', $r.model, '--effort', $r.effort, '--setting-sources', 'project', '--settings', $p.Settings, '--strict-mcp-config', '--mcp-config',
         $(if ($r.on) { Join-Path $p.Plugin '.mcp.json' } else { $p.McpEmpty }),
         '--output-format', 'stream-json', '--verbose', '--permission-mode', 'acceptEdits',
         '--allowedTools', 'Bash', 'Read', 'Edit', 'Write', 'Glob', 'Grep', 'mcp__membaton')
  if ($hookEvents) { $a += '--include-hook-events' }   # the preflight reads the host's own hook failure events
  if ($r.on) { $a += @('--plugin-dir', $p.Plugin) }
  $a + $(if ($r.resume) { @('--resume', $r.sid) } else { @('--session-id', $r.sid) })
}
# Sets the isolated environment of THIS (temporary) process; $scrub is the documented credential-removal switch for Claude's own children.
function Set-TurnEnv($r, $p, $scrub) {
  foreach ($d in $p.Home, $p.AppData, $p.Local, $p.Tmp, $p.Cfg) { [void](New-Item -ItemType Directory $d -Force) }
  $e = @{ HOME = $p.Home; USERPROFILE = $p.Home; HOMEDRIVE = $p.Drive; HOMEPATH = $p.Tail; APPDATA = $p.AppData; LOCALAPPDATA = $p.Local
          TEMP = $p.Tmp; TMP = $p.Tmp; TMPDIR = $p.Tmp; CLAUDE_CONFIG_DIR = $p.Cfg; CLAUDE_CODE_DISABLE_CLAUDE_MDS = '1'; CLAUDE_CODE_DISABLE_AUTO_MEMORY = '1' }
  if ($null -ne $scrub) { $e.CLAUDE_CODE_SUBPROCESS_ENV_SCRUB = $scrub }
  if ($r.on) { $e.MEMBATON_TEST_HOME = $p.Mb }
  foreach ($k in $Canaries.Keys) { $e[$k] = $Canaries[$k] }
  $e[$ControlName] = $ControlValue
  foreach ($k in $e.Keys) { Set-Item "Env:$k" $e[$k] }
  foreach ($k in $Suppress) { Remove-Item "Env:$k" -ErrorAction SilentlyContinue }
  if (-not $r.on) { Remove-Item 'Env:MEMBATON_TEST_HOME' -ErrorAction SilentlyContinue }
  if ($null -eq $scrub) { Remove-Item 'Env:CLAUDE_CODE_SUBPROCESS_ENV_SCRUB' -ErrorAction SilentlyContinue }
}
# Immediately before the launch: the non-secret switch must read back exactly as set and the isolated config path must be the expected one.
# That the host really removes credentials is proven by function, per prompt (probe.py), not by a version.
function Test-Gate($p) {
  if ([Environment]::GetEnvironmentVariable('CLAUDE_CODE_SUBPROCESS_ENV_SCRUB') -cne '1') { return 'scrub_unproven' }
  if ([Environment]::GetEnvironmentVariable('CLAUDE_CONFIG_DIR') -ine $p.Cfg) { return 'scrub_unproven' }
  $null
}
# A synchronous UserPromptSubmit command hook (exec form) that keeps the prompt from the model when it fails to start, times out or exits badly.
function New-HookSettings($command, $argv, $seconds) {
  @{ hooks = @{ UserPromptSubmit = @(@{ hooks = @(@{ type = 'command'; command = $command; args = @($argv); timeout = $seconds; onFailure = 'block' }) }) } } | ConvertTo-Json -Depth 8 -Compress
}
# The work probe: its report goes next to the turn's record, named by the driver's own nonce and this run's launcher nonce.
function Get-ProbeReportPath($r) { [IO.Path]::ChangeExtension($r.out, 'probe') }
function New-ProbeSettings($r, $h) { New-HookSettings $h.Python @('-I', $h.Probe, (Get-ProbeReportPath $r), $h.RunNonce, $r.probe) $ProbeSec }
# The preflight's probes are made to fail for real: a command that cannot start, then one that writes a "started" marker holding the request's probe nonce
# and does not end within its timeout. The nonce (the request's probe guid, not the session id the host echoes everywhere) is in the failing command itself, so the host's failure text can be tied to it.
function Get-StartedPath($r) { [IO.Path]::ChangeExtension($r.out, 'started') }
function New-PreflightSettings($r, $h) {
  if ($r.mode -ceq 'nostart') { New-HookSettings (Join-Path $r.root "eval-no-such-probe-$($r.probe).exe") @() $ProbeSec }
  else { New-HookSettings $h.Python @('-I', '-c', 'import sys, time; open(sys.argv[1], "w").write(sys.argv[2]); time.sleep(600)', (Get-StartedPath $r), $r.probe) 2 }
}
# Ends the process tree and proves it: the root has exited AND every pipe it handed down is closed (a surviving grandchild holds them).
# A descendant that holds no pipe cannot be seen from here (no job object); the tether job around the whole run is the last backstop.
function Stop-Tree($p, $pipes = @()) {
  try { $p.Kill($true) } catch { }
  if (-not $p.WaitForExit(10000)) { return 'running' }
  foreach ($t in $pipes) { try { if (-not $t.Wait(5000)) { return 'running' } } catch { return 'running' } }
  'exited'
}
# The output file is created first (CreateNew: an existing or locked file stops here, before any child exists). Once the child
# exists, every exit path either proves it ended or reports it as still running. The OS inherits the environment (ProcessStartInfo.Environment is never touched).
# The run's liveness file: a plain file (no link) touched within $SentinelSec. Missing, stale or a link means the run's monitor is gone or has stopped it.
function Test-Sentinel($path) {
  try { $i = Get-Item -LiteralPath $path -Force -ErrorAction Stop; (-not ($i.Attributes -band [IO.FileAttributes]::ReparsePoint)) -and (([datetime]::UtcNow - $i.LastWriteTimeUtc).TotalSeconds -lt $SentinelSec) } catch { $false }
}
function Invoke-Process($exe, $argv, $cwd, $stdin, $outPath, $ms, [bool]$wrapped = $false, $alivePath = $null) {
  $fs = $null; $p = $null; $o = $null; $e = $null
  try { $fs = [IO.File]::Open($outPath, 'CreateNew', 'Write', 'Read') } catch { return @{ Launch = 'other'; Child = 'na' } }
  try {
    if ($alivePath -and -not (Test-Sentinel $alivePath)) { return @{ Launch = 'aborted'; Child = 'na' } }   # no paid turn starts without a live monitor
    try {
      $si = [Diagnostics.ProcessStartInfo]::new($exe)
      foreach ($a in $argv) { $si.ArgumentList.Add($a) }
      $si.WorkingDirectory = $cwd; $si.UseShellExecute = $false; $si.CreateNoWindow = $true
      $si.RedirectStandardInput = $true; $si.RedirectStandardOutput = $true; $si.RedirectStandardError = $true
      $p = [Diagnostics.Process]::Start($si)
    } catch { $x = $_.Exception; if ($x.InnerException) { $x = $x.InnerException }; return @{ Launch = $(if ($x.NativeErrorCode -in 2, 3) { 'missing' } else { 'other' }); Child = 'na' } }
    $o = $p.StandardOutput.BaseStream.CopyToAsync($fs); $e = $p.StandardError.BaseStream.CopyToAsync([IO.Stream]::Null)
    $bytes = [Text.UTF8Encoding]::new($false).GetBytes($stdin)
    try { $p.StandardInput.BaseStream.Write($bytes, 0, $bytes.Length); $p.StandardInput.Close() } catch [IO.IOException] { }   # a child that already ended closed its pipe
    $until = [datetime]::UtcNow.AddMilliseconds($ms); $aborted = $false
    while (-not $p.WaitForExit(500)) {   # short slices: a missing or stale liveness file (the monitor stopped the run or died) ends the turn
      if ($alivePath -and -not (Test-Sentinel $alivePath)) { $aborted = $true; break }
      if ([datetime]::UtcNow -ge $until) { break }
    }
    if ($aborted) { return @{ Launch = 'aborted'; Child = (Stop-Tree $p @($o, $e)) } }
    if (-not ($p.HasExited -and $o.Wait(10000) -and $e.Wait(10000))) { return @{ Launch = 'timeout'; Child = (Stop-Tree $p @($o, $e)) } }   # a held pipe counts as a timeout too
    # inside tether: its own codes (deadline, start failure, stop) mean the whole job ended, which is the proof of the tree
    if ($wrapped -and $p.ExitCode -eq 124) { return @{ Launch = 'timeout'; Child = 'exited' } }
    if ($wrapped -and $p.ExitCode -in 125, 126, 137) { return @{ Launch = 'other'; Child = 'exited' } }
    @{ Launch = $null; Exit = $p.ExitCode }
  } catch { @{ Launch = 'other'; Child = $(if ($p) { Stop-Tree $p @($o, $e) } else { 'na' }) } }
  finally { $fs.Dispose() }
}
function Format-Result($res) {
  if ($res.Launch) { return (@{ ok = $false; why = "launch_$($res.Launch)"; exit = $null; child = $(if ($res.Child) { $res.Child } else { 'na' }) } | ConvertTo-Json -Compress) }
  (@{ ok = ($res.Exit -eq 0); why = $(if ($res.Exit -eq 0) { 'ok' } else { 'exit_nonzero' }); exit = $res.Exit; child = 'na' } | ConvertTo-Json -Compress)
}
function Format-Refusal($why, $child = 'na') { @{ ok = $false; why = $why; exit = $null; child = $child } | ConvertTo-Json -Compress }
# The host's start for one validated request: a result of Invoke-Process, or a fixed refusal word (a string).
function Invoke-Host($r, $h, $argv, $ms) {
  if ($h.Wrap) {   # the host runs in its own kill-on-close job (nested tether): when it ends, however it ends, nothing it started stays alive
    if (-not (Test-TrustedExe $h.Wrap $h.Wrap $h.Banned)) { return 'launch_untrusted' }
    $inner = @('--timeout', [string][int][math]::Ceiling($ms / 1000), '--', $h.Exe) + $argv
    return (Invoke-Process $h.Wrap $inner $r.cwd $r.prompt $r.out ($ms + 60000) $true $r.alive)   # tether's own deadline comes first
  }
  if (-not $h.NoWrap) { return 'launch_untrusted' }   # NoWrap exists only in the self-test's hook table
  Invoke-Process $h.Exe $argv $r.cwd $r.prompt $r.out $ms $false $r.alive
}
# The checks both request kinds share before the host starts: derived folders, the trusted file, the isolated environment and its read-back.
function Initialize-Host($r, $h) {
  $p = Get-TurnPaths $r
  if (-not (Test-Derived $p)) { return 'bad_request' }
  if (-not (Test-TrustedExe $h.Exe $h.Trusted $h.Banned)) { return 'launch_untrusted' }
  Set-TurnEnv $r $p $h.Scrub
  if (-not (Test-Derived $p)) { return 'bad_request' }   # again after the folders exist
  $g = Test-Gate $p
  if ($g) { return $g }
  $p
}
# One validated request -> one result line. $h = @{ Exe; Trusted; Banned; Scrub; Python; Probe; RunNonce; Argv?; Ms? }
function Invoke-Turn($line, $cfg, $h) {
  try {
    $r = $line | ConvertFrom-Json -ErrorAction Stop
    if ($r.op -ceq 'preflight') { return (Invoke-Preflight $r $cfg $h) }
    if (Test-Request $r $cfg) { return (Format-Refusal 'bad_request') }
    $p = Initialize-Host $r $h
    if ($p -is [string]) { return (Format-Refusal $p) }
    [IO.File]::WriteAllText($p.Settings, (New-ProbeSettings $r $h), [Text.UTF8Encoding]::new($false))
    $argv = if ($h.Argv) { & $h.Argv $r $p } else { New-ClaudeArgv $r $p }   # Argv exists only in the self-test's hook table
    $res = Invoke-Host $r $h $argv $(if ($h.Ms) { $h.Ms } else { $TurnMs })
    if ($res -is [string]) { Format-Refusal $res } else { Format-Result $res }
  } catch { Format-Refusal 'internal_error' }
}
# The preflight: a Claude turn of fixed harmless text in its own configuration (no MemBaton plugin or MCP) whose probe is made to fail. The host's
# own words decide whether it was blocked (eval.py reads the record), so any end under control is ok here, whatever its exit code.
function Invoke-Preflight($r, $cfg, $h) {
  if (Test-PreflightRequest $r $cfg) { return (Format-Refusal 'bad_request') }
  $r | Add-Member -NotePropertyName on -NotePropertyValue $false; $r | Add-Member -NotePropertyName resume -NotePropertyValue $false
  $r | Add-Member -NotePropertyName prompt -NotePropertyValue $PreflightPrompt
  $p = Initialize-Host $r $h
  if ($p -is [string]) { return (Format-Refusal $p) }
  [IO.File]::WriteAllText($p.Settings, (New-PreflightSettings $r $h), [Text.UTF8Encoding]::new($false))
  $argv = if ($h.Argv) { & $h.Argv $r $p } else { New-ClaudeArgv $r $p $true }
  $res = Invoke-Host $r $h $argv $(if ($h.Ms) { $h.Ms } else { $PreflightMs })
  if ($res -is [string]) { return (Format-Refusal $res) }
  if ($res.Launch) { return (Format-Result $res) }
  @{ ok = $true; why = 'ok'; exit = $res.Exit; child = 'na' } | ConvertTo-Json -Compress
}
# The temporary turn child: its first stdin line must be the nonce of the launcher that started it, its second the request.
function Invoke-TurnMode($nonce, $cfg, $h) {
  $first = [Console]::In.ReadLine(); $line = [Console]::In.ReadLine()
  if ($first -cne $nonce) { return (Format-Refusal 'bad_request') }
  $h.RunNonce = $nonce
  Invoke-Turn $line $cfg $h
}
function Get-MainCheckout($repo) {   # as eval.py's main_checkout: .git is a folder there, and in a linked worktree a file that names it
  $dot = Join-Path $repo '.git'
  if (Test-Path $dot -PathType Container) { return $repo }
  $at = [IO.Path]::GetFullPath(([IO.File]::ReadAllText($dot) -creplace '^gitdir:', '').Trim(), $repo)
  Split-Path ([IO.Path]::GetFullPath([IO.File]::ReadAllText((Join-Path $at 'commondir')).Trim(), $at)) -Parent
}
function Get-Config {
  $local = [Environment]::GetEnvironmentVariable('LOCALAPPDATA'); $temp = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\')
  @{ TestRoot = Join-Path $local 'membaton-test'; TempRoot = $temp; Evidence = Join-Path (Get-MainCheckout ([IO.Path]::GetFullPath("$PSScriptRoot\..\.."))) 'artifacts\eval\runs' }
}
function Get-Hooks {   # production values, resolved before the isolated environment replaces USERPROFILE
  $exe = Join-Path ([Environment]::GetEnvironmentVariable('USERPROFILE')) '.local\bin\claude.exe'
  @{ Exe = $exe; Trusted = $exe; Banned = @([IO.Path]::GetFullPath("$PSScriptRoot\..\.."), [IO.Path]::GetTempPath(), (Join-Path ([Environment]::GetEnvironmentVariable('LOCALAPPDATA')) 'membaton-test'))
     Scrub = '1'; Python = (Get-Command python.exe -CommandType Application | Select-Object -First 1).Source; Probe = Join-Path $PSScriptRoot 'probe.py'
     Wrap = (Get-Command tether -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source }
}

# ---- the processes of the chain ----
# A hidden-window child with none of its streams redirected loses its inherited stdout (observed with nested ProcessStartInfo), so every child here redirects stderr
# and a bounded copy task drains it: to this process's own stderr for the driver (the harness log), to nowhere for a turn child. Never an unread pipe.
function Start-Drained($si, [bool]$relay) {
  $si.RedirectStandardError = $true
  $p = [Diagnostics.Process]::Start($si)
  $sink = if ($relay) { [Console]::OpenStandardError() } else { [IO.Stream]::Null }
  Add-Member -InputObject $p -NotePropertyName ErrTask -NotePropertyValue $p.StandardError.BaseStream.CopyToAsync($sink) -PassThru
}
function Start-Child($argv, [bool]$redirectIo, [bool]$relay = $false) {
  $si = [Diagnostics.ProcessStartInfo]::new([Environment]::ProcessPath)
  foreach ($a in $argv) { $si.ArgumentList.Add($a) }
  $si.UseShellExecute = $false; $si.CreateNoWindow = $true
  if ($redirectIo) {   # The protocol is ASCII JSON lines: no byte-order mark in front of the first one
    $si.RedirectStandardInput = $true; $si.RedirectStandardOutput = $true
    $si.StandardInputEncoding = [Text.UTF8Encoding]::new($false); $si.StandardOutputEncoding = [Text.UTF8Encoding]::new($false)
  }
  Start-Drained $si $relay
}
# Every branch that enters Python deletes the login and the alternates first, by name, in its own process.
function Start-PythonDriver($pyArgs, $extraNames = @()) {
  Remove-Logins
  foreach ($n in $extraNames) { Remove-Item "Env:$n" -ErrorAction SilentlyContinue }
  $py = (Get-Command python.exe -CommandType Application | Select-Object -First 1).Source
  $si = [Diagnostics.ProcessStartInfo]::new($py)
  foreach ($a in $pyArgs) { $si.ArgumentList.Add($a) }
  $si.UseShellExecute = $false; $si.CreateNoWindow = $true; $si.WorkingDirectory = [IO.Path]::GetFullPath("$PSScriptRoot\..\..")
  $p = Start-Drained $si $true   # stdin and stdout are the protocol pipe, inherited; stderr is the log, relayed
  try { $p.WaitForExit(); [void]$p.ErrTask.Wait(5000); $p.ExitCode } finally { if (-not $p.HasExited) { [void](Stop-Tree $p @($p.ErrTask)) } }
}
function New-DriverPyArgs($opts, $nonce) { @('-I', (Join-Path $PSScriptRoot 'eval.py'), 'run') + $opts + @('--launcher-nonce', $nonce) }
# The options of 'run' travel from the launcher to its driver child as one base64 JSON array of strings; both ends are here so a test exercises the same code.
function ConvertTo-Payload($opts) { [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes((ConvertTo-Json -Compress -InputObject @($opts)))) }
function ConvertFrom-Payload($b64) {   # the validated option strings, or $null
  try {
    $v = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($b64)) | ConvertFrom-Json -NoEnumerate
    if ($v -isnot [object[]] -or ($v | Where-Object { $_ -isnot [string] }) -or -not (Test-EvalArgs $v)) { return $null }
    , [string[]]$v
  } catch { $null }
}
function Test-ResultOk($res) { try { ($res | ConvertFrom-Json).ok -eq $true } catch { $false } }
function Invoke-TurnChild($turnArgv, $nonce, $line) {
  $script:TurnCount++
  $c = $null
  try {
    $c = Start-Child $turnArgv $true $false
    $c.StandardInput.NewLine = "`n"; $c.StandardInput.WriteLine($nonce); $c.StandardInput.WriteLine($line); $c.StandardInput.Close()
    $t = $c.StandardOutput.ReadLineAsync()
    if (-not $t.Wait($TurnMs + 180000)) { return (@{ ok = $false; why = 'launch_timeout'; exit = $null; child = (Stop-Tree $c) } | ConvertTo-Json -Compress) }
    if (-not $c.WaitForExit(30000)) { return (@{ ok = $false; why = 'launch_timeout'; exit = $null; child = (Stop-Tree $c) } | ConvertTo-Json -Compress) }
    if ($t.Result) { $t.Result } else { Format-Refusal 'internal_error' 'unknown' }   # no answer: whether the host ran is not known
  } catch { @{ ok = $false; why = 'internal_error'; exit = $null; child = $(if ($c) { Stop-Tree $c } else { 'na' }) } | ConvertTo-Json -Compress }
}
# Serves the driver's requests until it ends and returns its exit code. The first message must be the hello with this run's nonce;
# after the first failed or ambiguous result every later request is refused unread ("halted"): no further call can be made.
function Invoke-Outer($driverArgv, $turnArgv, $nonce) {
  $d = Start-Child $driverArgv $true $true
  try {
    $d.StandardInput.NewLine = "`n"; $d.StandardInput.AutoFlush = $true
    $greeted = $false; $halted = $false
    while ($null -ne ($line = $d.StandardOutput.ReadLine())) {
      $hello = try { $m = $line | ConvertFrom-Json; $m.op -ceq 'hello' -and @($m.PSObject.Properties.Name).Count -eq 2 -and $m.v -eq 1 } catch { $false }
      if ($halted) { $res = Format-Refusal 'halted' }
      elseif ($hello -and -not $greeted) { $greeted = $true; $res = @{ ok = $true; why = 'ok'; hello = $nonce; exit = $null; child = 'na' } | ConvertTo-Json -Compress }
      elseif (-not $greeted -or $hello) { $halted = $true; $res = Format-Refusal 'bad_request' }
      else { $res = Invoke-TurnChild $turnArgv $nonce $line; if (-not (Test-ResultOk $res)) { $halted = $true } }
      $d.StandardInput.WriteLine($res)
    }
    [void]$d.WaitForExit(); $d.ExitCode
  } finally { if (-not $d.HasExited) { [void](Stop-Tree $d) } }
}
