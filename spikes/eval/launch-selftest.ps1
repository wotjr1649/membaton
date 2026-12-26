# Synthetic self-test of the evaluation launcher (spikes/eval). It never starts Claude Code, Codex, a daemon or the network: the "Claude"
# is an inert Python test double behind a genuine installed executable, driven through the same outer/driver/turn-child code the
# real launcher uses (launch-lib.ps1). The test doubles live only in this file; launch.ps1 cannot reach them.
#   pwsh -NoProfile -File spikes/eval/launch-selftest.ps1
# Output: fixed check names with PASS/FAIL, nothing else. No variable value is ever read or printed.
param([switch]$ChildDriver, [switch]$ChildTurn, [string]$Nonce, [string]$Cfg, [string]$B64)
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\launch-lib.ps1"
# M1: before any child, double or test input exists, the real login variable and every alternate are deleted BY NAME from this process
# (the self-test's own children are started later and inherit only the inert values set below, as the real chain's turn child inherits the login).
if (-not ($ChildTurn -or $ChildDriver)) { Remove-Logins }

$Py = (Get-Command python.exe -CommandType Application | Select-Object -First 1).Source
$Pwsh = [Environment]::ProcessPath
$Repo = [IO.Path]::GetFullPath("$PSScriptRoot\..\..")
$Double = $null   # set below inside the test's own folder; a child process gets it through its configuration

if ($ChildTurn) {   # the temporary turn child of the self-test chain: the production Invoke-TurnMode with this test's hook table
  $c = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($Cfg)) | ConvertFrom-Json
  $paths = @{ TestRoot = $c.TestRoot; TempRoot = $c.TempRoot; Evidence = $c.Evidence }   # (not named $cfg: that is the -Cfg parameter, a string)
  $Double = $c.Double
  $exe = if ($c.TrustedExe) { $c.TrustedExe } else { $Py }
  $h = @{ Exe = $Py; Trusted = $exe; Banned = @($Repo); Scrub = $c.Scrub; Ms = [int]$c.Ms; Python = $Py; Probe = $(if ($c.Probe) { $c.Probe } else { Join-Path $PSScriptRoot 'probe.py' })
          Wrap = $c.Tether; NoWrap = [bool]$c.NoWrap
          Argv = { param($r, $p) @('-I', $Double, $c.Mode, ($c.Names | ConvertTo-Json -Compress), $c.PidFile, $r.sid, $p.Settings, $(if ($c.Scrubber) { $c.Scrubber } else { 'full' })) }.GetNewClosure() }
  if ($c.SentinelSec) { $SentinelSec = [int]$c.SentinelSec }   # (the self-test shortens the freshness bound; the real entry never does)
  [Console]::Out.WriteLine((Invoke-TurnMode $Nonce $paths $h)); exit 0
}
if ($ChildDriver) { # the driver child of the self-test chain: the production Start-PythonDriver, or a scripted client of the protocol
  $c = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($Cfg)) | ConvertFrom-Json
  if ($c.Proto) {
    $replies = foreach ($line in [IO.File]::ReadAllLines($c.Proto)) { [Console]::Out.WriteLine($line); [Console]::Out.Flush(); [Console]::In.ReadLine() }
    [IO.File]::WriteAllLines($c.Replies, [string[]]@($replies)); Remove-Logins; exit 0
  }
  $opts = ConvertFrom-Payload $B64   # the production transport of the run options
  if ($null -eq $opts) { exit 2 }
  $extra = if ($c.KeepSentinel) { @() } else { @($c.Sentinel) }
  $a = @('-I', (Join-Path $PSScriptRoot 'eval.py'), 'guardcheck') + $opts + @('--launcher-nonce', $Nonce, '--sentinel', $c.Sentinel,
        '--watch', $c.Login, '--watch', $c.Alt, '--local', $c.Local, '--temp', $c.Temp, '--runs', $c.Runs, '--report', $c.Report) + $(if ($c.Second) { @('--second') } else { @() })
  exit (Start-PythonDriver $a $extra)
}

$script:Pass = 0; $script:Fail = 0
function Check($name, $ok) { if ($ok -eq $true) { $script:Pass++; "PASS $name" } else { $script:Fail++; "FAIL $name" } }
$Base = Join-Path ([IO.Path]::GetTempPath()) ('ls0018eg-' + [guid]::NewGuid().ToString('N').Substring(0, 12))
[void](New-Item -ItemType Directory $Base)
$done = $false; $left = $true; $Links = [Collections.Generic.List[string]]::new(); $Pins = [Collections.Generic.List[Diagnostics.Process]]::new(); $TestStart = [datetime]::Now.AddSeconds(-5)
[void](New-Item -ItemType Directory (Join-Path $Base 'tools')); $Double = Join-Path $Base 'tools\double.py'
# A leftover grandchild is stopped only through a process object held since it was identified (its command line names this test's own folder and it started
# after this test did); never by a bare id that might have been reused, and never by taskkill. The surrounding tether job is the backstop.
# Read-only: is the process of this pid file alive AND ours (its command line names this test's folder)? A reused id answers false.
function Test-Alive($pidFile) {
  if (-not (Test-Path $pidFile)) { return $false }
  $id = [int](Get-Content $pidFile); $cl = (Get-CimInstance Win32_Process -Filter "ProcessId=$id" -ErrorAction SilentlyContinue).CommandLine
  [bool]($cl -and $cl.Contains($Base))
}
function Add-Pin($id) {
  $pr = Get-Process -Id $id -ErrorAction SilentlyContinue
  if ($pr) { $cl = (Get-CimInstance Win32_Process -Filter "ProcessId=$id" -ErrorAction SilentlyContinue).CommandLine
    if ($cl -and $cl.Contains($Base) -and $pr.StartTime -ge $TestStart) { $Pins.Add($pr); return $pr } }
  $null
}
function New-Junction($link, $target) { [void](New-Item -ItemType Directory $target -Force); cmd /c mklink /J "$link" "$target" | Out-Null; $Links.Add($link); [IO.Directory]::Exists($link) }
$Tether = (Get-Command tether -CommandType Application | Select-Object -First 1).Source
$Names = @($LoginVar, 'ANTHROPIC_API_KEY', 'EVALGUARD_PLAIN', "EVALGUARD_SENT_$([guid]::NewGuid().ToString('N').Substring(0, 8))")
$Sentinel = $Names[3]
try {
  # inert synthetic inputs, set only after the real names are gone: the login name with an inert value, one alternate, a plain variable, a value-shaped sentinel
  Set-Item "Env:$LoginVar" 'inert-secret-login'; Set-Item 'Env:ANTHROPIC_API_KEY' 'inert-secret-alt'; Set-Item 'Env:EVALGUARD_PLAIN' 'keep-me'; Set-Item "Env:$Sentinel" 'inert-secret-sentinel'
  . { Remove-Logins }   # (sanity of the helper itself on a copy of the request below)
  Set-Item "Env:$LoginVar" 'inert-secret-login'; Set-Item 'Env:ANTHROPIC_API_KEY' 'inert-secret-alt'

  # ---- the double itself: the documented switch, a negative control, no unconditional deletion ----
  [IO.File]::WriteAllText($Double, @'
import json, os, re, subprocess, sys, time
CRED = re.compile(r"(TOKEN|SECRET|KEY|PASSWORD|CREDENTIAL)", re.I)
def scrubbed(env):
    if env.get("CLAUDE_CODE_SUBPROCESS_ENV_SCRUB") != "1":
        return dict(env)  # without the switch nothing is removed
    return {k: v for k, v in env.items() if not CRED.search(k) and not v.startswith("inert-secret") and k != "CLAUDE_CONFIG_DIR"}
def report(who, names):
    e = os.environ
    return {"who": who, "seen": {n: n in e for n in names}, "scrub": e.get("CLAUDE_CODE_SUBPROCESS_ENV_SCRUB"), "cfg_var": "CLAUDE_CONFIG_DIR" in e,
            "cfg_ok": e.get("CLAUDE_CONFIG_DIR") == os.path.join(e.get("USERPROFILE", ""), ".claude"), "mb": "MEMBATON_TEST_HOME" in e,
            "la": e.get("LOCALAPPDATA", "")}
mode, names, pidfile = sys.argv[1], json.loads(sys.argv[2]), sys.argv[3] if len(sys.argv) > 3 else ""
sid = sys.argv[4] if len(sys.argv) > 4 else ""
settings = sys.argv[5] if len(sys.argv) > 5 else ""
scrubber = sys.argv[6] if len(sys.argv) > 6 else "full"   # how much of the documented scrub this stand-in build applies to its hooks
def hook_env():
    env = dict(os.environ)
    if scrubber == "none" or env.get("CLAUDE_CODE_SUBPROCESS_ENV_SCRUB") != "1":
        return env
    if scrubber == "partial":   # the earlier rules: only these two variables
        return {k: v for k, v in env.items() if k not in ("ANTHROPIC_API_KEY", "AWS_SECRET_ACCESS_KEY")}
    return scrubbed(env)
def hook_block():
    """Claude's synchronous UserPromptSubmit command hook with onFailure block: a hook that cannot start, times out or exits nonzero keeps the prompt from
    the model. None when the prompt may go on, else this stand-in's own hook failure line (its wording is a guess at the host's, which is not documented)."""
    if not settings or not os.path.exists(settings):
        return None
    h = json.load(open(settings, encoding="utf-8"))["hooks"]["UserPromptSubmit"][0]["hooks"][0]
    assert h["onFailure"] == "block" and h["type"] == "command"
    cmd = " ".join([h["command"], *h["args"]])
    try:
        r = subprocess.run([h["command"], *h["args"]], input=json.dumps({"session_id": sid}), env=hook_env(), capture_output=True, text=True, timeout=h["timeout"])
    except OSError:
        return 'UserPromptSubmit hook error: [' + cmd + ']: failed; blocking because onFailure is "block"'
    except subprocess.TimeoutExpired:
        return 'UserPromptSubmit hook error: [' + cmd + ']: timed out; blocking because onFailure is "block"'
    return None if r.returncode == 0 and r.stdout == "" else 'UserPromptSubmit hook error: [' + cmd + ']: failed; blocking because onFailure is "block"'
if mode == "grand":
    print(json.dumps(report("grand", names)), flush=True); sys.exit(0)
if mode == "sleeper":
    time.sleep(int(sys.argv[2]) if sys.argv[2].isdigit() else 30); sys.exit(0)
sys.stdin.read()
why = hook_block()
if why:   # blocked: the model never replies, the host reports the hook failure and ends with its own error result
    print(json.dumps({"type": "system", "subtype": "hook_response", "output": why}), flush=True)
    print(json.dumps({"type": "result", "subtype": "error_during_execution", "is_error": True, "session_id": sid}), flush=True)
    sys.exit(1)
print(json.dumps(report("child", names)), flush=True)
if mode == "ok" and sid:  # the records a finished Claude turn leaves: its stdout events and a transcript in its own profile
    d = os.path.join(os.environ["USERPROFILE"], ".claude", "projects", "synthetic")
    os.makedirs(d, exist_ok=True)
    open(os.path.join(d, sid + ".jsonl"), "a").write("{}\n")
    print(json.dumps({"type": "system", "subtype": "init", "session_id": sid, "memory_paths": []}), flush=True)
    print(json.dumps({"type": "result", "subtype": "success", "is_error": False, "session_id": sid, "usage": {}, "total_cost_usd": 0, "num_turns": 1}), flush=True)
if mode == "fail":
    sys.exit(3)
if mode == "tick":  # a host that keeps working: one line every half second
    for _ in range(80):
        open(pidfile + ".tick", "a").write("x\n")
        time.sleep(0.5)
    sys.exit(0)
if mode == "orphan":  # a grandchild with no inherited handle at all, outliving its parent
    g = subprocess.Popen([sys.executable, "-I", __file__, "sleeper", "40"], env=scrubbed(os.environ), stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, close_fds=True)
    open(pidfile, "w").write(str(g.pid))
    sys.exit(0)
if mode in ("hang", "detach"):
    g = subprocess.Popen([sys.executable, "-I", __file__, "sleeper", "40"], env=scrubbed(os.environ))  # holds the inherited pipes
    open(pidfile, "w").write(str(g.pid))
    if mode == "hang":
        time.sleep(60)
    sys.exit(0)
g = subprocess.run([sys.executable, "-I", __file__, "grand", json.dumps(names)], env=scrubbed(os.environ), capture_output=True, text=True)
print(g.stdout.strip(), flush=True)
'@, [Text.UTF8Encoding]::new($false))
  $dir0 = Join-Path $Base 'direct'; [void](New-Item -ItemType Directory $dir0)
  function Get-Seen($path) { if (-not (Test-Path $path)) { return @() }; @(Get-Content $path | Where-Object { $_ -like '{*' } | ForEach-Object { $_ | ConvertFrom-Json }) }
  $nm = $Names | ConvertTo-Json -Compress
  $o1 = Join-Path $dir0 'neg.jsonl'; $r1 = Invoke-Process $Py @('-I', $Double, 'ok', $nm, 'x') $dir0 '' $o1 60000   # no switch: the control that exposes the markers
  $g1 = (Get-Seen $o1 | Where-Object who -eq 'grand').seen
  Check 'double-negative-control-exposes-markers' ($r1.Launch -eq $null -and $g1.$LoginVar -and $g1.ANTHROPIC_API_KEY -and $g1.$Sentinel -and $g1.EVALGUARD_PLAIN)
  $env:CLAUDE_CODE_SUBPROCESS_ENV_SCRUB = '1'
  $o2 = Join-Path $dir0 'pos.jsonl'; $r2 = Invoke-Process $Py @('-I', $Double, 'ok', $nm, 'x') $dir0 '' $o2 60000
  Remove-Item Env:CLAUDE_CODE_SUBPROCESS_ENV_SCRUB
  $s2 = Get-Seen $o2; $c2 = $s2 | Where-Object who -eq 'child'; $g2 = ($s2 | Where-Object who -eq 'grand').seen
  Check 'double-switch-removes-credentials-by-name-and-shape' ($r2.Launch -eq $null -and -not $g2.$LoginVar -and -not $g2.ANTHROPIC_API_KEY -and -not $g2.$Sentinel)
  Check 'double-switch-keeps-plain-variable' ($g2.EVALGUARD_PLAIN -eq $true)
  Check 'double-claude-itself-inherits-login-as-designed' ($c2.seen.$LoginVar -eq $true)

  # ---- request validation (pure) ----
  $cd = Join-Path $Base 'cfg'; $cfg0 = @{ TestRoot = Join-Path $cd 'local\membaton-test'; TempRoot = Join-Path $cd 'temp'; Evidence = Join-Path $cd 'runs' }
  foreach ($d in $cfg0.TestRoot, $cfg0.TempRoot, $cfg0.Evidence) { [void](New-Item -ItemType Directory $d -Force) }
  # one runs folder for every worktree: that of the main checkout, as eval.py's RUNS
  $mainAt = Join-Path $Base 'main'; $linked = Join-Path $mainAt 'artifacts\wt'; $gitAt = Join-Path $mainAt '.git\worktrees\wt'
  foreach ($d in $gitAt, $linked) { [void](New-Item -ItemType Directory $d -Force) }
  [IO.File]::WriteAllText((Join-Path $gitAt 'commondir'), "../..`n"); [IO.File]::WriteAllText((Join-Path $linked '.git'), "gitdir: $($gitAt.Replace('\', '/'))`n")
  Check 'runs-folder-of-the-main-checkout' ((Get-MainCheckout $linked) -ieq $mainAt -and (Get-MainCheckout $mainAt) -ieq $mainAt -and (Get-Config).Evidence -ieq (Join-Path (Get-MainCheckout $Repo) 'artifacts\eval\runs'))
  $script:ReqN = 0
  function New-Req($cfg, $over = @{}) {
    $script:ReqN++
    # a real paired run's folder name
    $root = Join-Path $cfg.TestRoot 'eval-20261213-010203-claude-codex+codex-claude-claude-codex-1-main-1'; [void](New-Item -ItemType Directory (Join-Path $root 'work') -Force)
    $r = [ordered]@{ v = 1; op = 'claude'; role = 'a'; on = $true; model = 'sonnet'; effort = 'medium'; sid = '11111111-2222-3333-4444-555555555555'; resume = $false
      root = $root; homes = (Join-Path $cfg.TempRoot 'tmp0123456789ab'); cwd = (Join-Path $root 'work'); out = (Join-Path $cfg.Evidence "o$($script:ReqN).jsonl"); alive = (Join-Path $cfg.Evidence 'alive.flag'); prompt = 'synthetic prompt'; probe = '66666666-7777-8888-9999-000000000000' }
    [IO.File]::WriteAllText($r.alive, '')   # the run's monitor keeps this fresh in a real run
    foreach ($k in $over.Keys) { if ($null -eq $over[$k] -and $k -like '-*') { $r.Remove($k.Substring(1)) } else { $r[$k] = $over[$k] } }
    $r
  }
  function Test-Json($r, $cfg) { Test-Request ((($r | ConvertTo-Json -Compress) | ConvertFrom-Json)) $cfg }   # through JSON: v arrives as Int64
  Check 'request-valid-int64-version' ($null -eq (Test-Json (New-Req $cfg0) $cfg0))
  Check 'request-valid-off' ($null -eq (Test-Json (New-Req $cfg0 @{ on = $false; role = 'b-off' }) $cfg0))
  $bad = @{ 'version-2' = @{ v = 2 }; 'version-string' = @{ v = '1' }; 'op' = @{ op = 'run' }; 'role' = @{ role = 'x' }; 'on-string' = @{ on = 'true' }; 'resume-string' = @{ resume = 'false' }
    'model-injection' = @{ model = 'a;b' }; 'effort' = @{ effort = 'ultra' }; 'sid' = @{ sid = 'not-a-guid' }; 'extra-field' = @{ extra = 1 }; 'missing-field' = @{ '-prompt' = $null }
    'root-outside' = @{ root = (Join-Path $cd 'other') }; 'root-leaf' = @{ root = (Join-Path $cfg0.TestRoot 'plain') }; 'homes-leaf' = @{ homes = (Join-Path $cfg0.TempRoot 'tmpXYZ') }
    'cwd-outside' = @{ cwd = $cd }; 'out-ext' = @{ out = (Join-Path $cfg0.Evidence 'o.txt') }; 'out-outside' = @{ out = (Join-Path $cd 'o.jsonl') }; 'prompt-type' = @{ prompt = 5 }; 'probe-not-a-guid' = @{ probe = 'x' }; 'probe-type' = @{ probe = 5 }; 'missing-probe' = @{ '-probe' = $null }; 'alive-name' = @{ alive = (Join-Path $cfg0.Evidence 'stop.txt') }; 'alive-elsewhere' = @{ alive = (Join-Path $cd 'alive.flag') } }
  foreach ($k in $bad.Keys) { Check "request-refused-$k" ((Test-Json (New-Req $cfg0 $bad[$k]) $cfg0) -eq 'bad_request') }
  Check 'request-not-an-object' ((Test-Request 'x' $cfg0) -eq 'bad_request')
  $jl = Join-Path $cfg0.TempRoot 'tmpaaaaaaaaaaaa'; $tgt = Join-Path $Base 'outside-home'
  [void](New-Junction $jl $tgt); [IO.File]::WriteAllText((Join-Path $tgt 'marker.txt'), 'benign')
  Check 'request-refused-linked-homes' ((Test-Json (New-Req $cfg0 @{ homes = $jl }) $cfg0) -eq 'bad_request')
  $ol = Join-Path $cfg0.Evidence 'linkdir'; [void](New-Junction $ol (Join-Path $Base 'outside-out'))
  Check 'request-refused-linked-out-parent' ((Test-Json (New-Req $cfg0 @{ out = (Join-Path $ol 'o.jsonl') }) $cfg0) -eq 'bad_request')
  $rq = New-Req $cfg0; $pp = Get-TurnPaths ([pscustomobject]$rq); $hl = Join-Path $cfg0.TempRoot 'tmpbbbbbbbbbbbb'; [void](New-Item -ItemType Directory $hl)
  $rq2 = New-Req $cfg0 @{ homes = $hl }; [void](New-Junction (Join-Path $hl 'a') (Join-Path $Base 'outside-role'))
  Check 'derived-paths-refuse-linked-profile' (-not (Test-Derived (Get-TurnPaths ([pscustomobject]$rq2))))
  Check 'derived-paths-accept-plain' (Test-Derived $pp)

  # ---- options of run, and their transport ----
  $good = @('--pairs', 'claude-codex,codex-claude', '--conds', 'on,off,ideal,now', '--reps', '1', '--probe-home', '--codex-home', 'C:\x\codex-home', '--skills-inventory', 'C:\x\inv\skills.json', '--skills-inventory-sha256', ('ab' * 32))
  Check 'options-accept-real-set' (Test-EvalArgs $good)
  foreach ($b in @(@('--evil'), @('--pairs', 'x'), @('--pairs'), @('--reps', '0'), @('--claude-model', 'a;b'), @('-Check'), @('--codex-home', 'rel'), @('--conds', 'on,,off'), @('--skills-inventory', 'rel\x.json'), @('--skills-inventory-sha256', ('AB' * 32)), @('--skills-inventory-sha256', 'ab'), @('--skills-inventory'))) { Check "options-refuse-$($b -join '_')" (-not (Test-EvalArgs $b)) }
  $part = @('--part', 'e10', '--codex-home', 'C:\x\codex-home', '--declaration', 'C:\x\decl.json', '--declaration-sha256', ('ab' * 32), '--resume', 'C:\x\run1,C:\x\run2', '--harness-cause', 'the lock of the home was left', '--summary-relay', '50123')
  Check 'options-accept-a-part' (Test-EvalArgs $part)
  foreach ($b in @(@('--part', 'e12'), @('--summary-relay', '80;x'), @('--declaration', 'rel'), @('--declaration-sha256', 'ab'), @('--resume', 'rel'), @('--harness-cause', 'a; b & c | d e f'))) { Check "options-refuse-$($b -join '_')" (-not (Test-EvalArgs $b)) }
  foreach ($r in 's1', 's2', 's3') { Check "request-accept-role-$r" ($null -eq (Test-Json (New-Req $cfg0 @{ role = $r }) $cfg0)) }
  Check 'request-refuse-role-s4' ((Test-Json (New-Req $cfg0 @{ role = 's4' }) $cfg0) -eq 'bad_request')
  $p = ConvertFrom-Payload (ConvertTo-Payload $good)
  Check 'payload-roundtrip-13-flat-strings' ($p.Count -eq 13 -and ($p | Where-Object { $_ -isnot [string] }).Count -eq 0 -and (($p -join '|') -ceq ($good -join '|')))
  Check 'payload-roundtrip-empty' ($null -ne (ConvertFrom-Payload (ConvertTo-Payload @())) -and (ConvertFrom-Payload (ConvertTo-Payload @())).Count -eq 0)
  $enc = { param($j) [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($j)) }
  Check 'payload-refuses-nested' ($null -eq (ConvertFrom-Payload (& $enc '[["--reps","1"]]')))
  Check 'payload-refuses-non-string' ($null -eq (ConvertFrom-Payload (& $enc '["--reps",1]')))
  Check 'payload-refuses-unknown-option' ($null -eq (ConvertFrom-Payload (& $enc '["--evil","x"]')))
  Check 'payload-refuses-garbage' ($null -eq (ConvertFrom-Payload 'not base64!'))

  # ---- argv: the baseline harness's, in order ----
  $rq3 = [pscustomobject](New-Req $cfg0); $pp3 = Get-TurnPaths $rq3
  $argHead = { param($pp) @('-p', '--model', 'sonnet', '--effort', 'medium', '--setting-sources', 'project', '--settings', $pp.Settings, '--strict-mcp-config', '--mcp-config') }
  $tail = @('--output-format', 'stream-json', '--verbose', '--permission-mode', 'acceptEdits', '--allowedTools', 'Bash', 'Read', 'Edit', 'Write', 'Glob', 'Grep', 'mcp__membaton')
  $on = New-ClaudeArgv $rq3 $pp3
  Check 'argv-on-matches-baseline' ((($on -join '|') -ceq (((& $argHead $pp3) + @((Join-Path $pp3.Plugin '.mcp.json')) + $tail + @('--plugin-dir', $pp3.Plugin, '--session-id', $rq3.sid)) -join '|')))
  $rq4 = [pscustomobject](New-Req $cfg0 @{ on = $false; role = 'b-off'; resume = $true }); $pp4 = Get-TurnPaths $rq4
  Check 'argv-off-resume-matches-baseline' (((New-ClaudeArgv $rq4 $pp4) -join '|') -ceq (((& $argHead $pp4) + @($pp4.McpEmpty) + $tail + @('--resume', $rq4.sid)) -join '|'))

  # ---- version and trust gates ----
  Check 'no-version-gate-remains-in-the-launcher-library' (-not (Get-Command Get-SupportedVersion -ErrorAction SilentlyContinue) -and -not (Test-Path Variable:MinVersion) -and -not (Test-Path Variable:FileVersion))
  $gateText = (Get-Content (Join-Path $PSScriptRoot 'launch.ps1') -Raw) + (Get-Content (Join-Path $PSScriptRoot 'launch-lib.ps1') -Raw)
  Check 'no-version-gate-or-handoff-remains-in-the-launcher-text' ($gateText -cnotmatch ('version' + '_unproven|Claude' + 'Version|Supported' + 'Version|Min' + 'Version|VersionOf'))
  Check 'exe-accepts-genuine-pe' (Test-TrustedExe $Py $Py @($Repo))
  Check 'exe-refuses-other-path' (-not (Test-TrustedExe $Pwsh $Py @($Repo)))
  Check 'exe-refuses-relative' (-not (Test-TrustedExe 'python.exe' 'python.exe' @()))
  Check 'exe-refuses-banned-area' (-not (Test-TrustedExe $Py $Py @((Split-Path $Py -Parent))))
  $notPe = $PSCommandPath   # this script: a genuine file that is not a PE image
  Check 'exe-refuses-non-pe' (-not (Test-TrustedExe $notPe $notPe @()))

  # ---- the temporary turn child (production boundary), one request each ----
  $script:Case = 0
  function New-PreReq($cfg, $mode, $over = @{}) {
    $script:ReqN++
    $root = Join-Path $cfg.TestRoot 'eval-20261213-010203-claude-codex+codex-claude-preflight'; [void](New-Item -ItemType Directory (Join-Path $root 'work') -Force)
    $r = [ordered]@{ v = 1; op = 'preflight'; mode = $mode; role = 'preflight'; model = 'sonnet'; effort = 'medium'; sid = '11111111-2222-3333-4444-555555555555'; probe = '99999999-8888-7777-6666-555555555555'
      root = $root; homes = (Join-Path $cfg.TempRoot 'tmp0123456789ab'); cwd = (Join-Path $root 'work'); out = (Join-Path $cfg.Evidence "pre$($script:ReqN).jsonl"); alive = (Join-Path $cfg.Evidence 'alive.flag') }
    [IO.File]::WriteAllText($r.alive, '')
    foreach ($k in $over.Keys) { if ($null -eq $over[$k] -and $k -like '-*') { $r.Remove($k.Substring(1)) } else { $r[$k] = $over[$k] } }
    $r
  }
  function Invoke-One($over, $reqOver = @{}, $lineOverride = $null, [switch]$BadNonce, [switch]$NoAlive, [string]$Pre = '') {
    $script:Case++
    $cdir = Join-Path $Base "one$($script:Case)"; $cfg = @{ TestRoot = Join-Path $cdir 'local\membaton-test'; TempRoot = Join-Path $cdir 'temp'; Evidence = Join-Path $cdir 'runs' }
    foreach ($d in $cfg.TestRoot, $cfg.TempRoot, $cfg.Evidence) { [void](New-Item -ItemType Directory $d -Force) }
    $c = @{ TestRoot = $cfg.TestRoot; TempRoot = $cfg.TempRoot; Evidence = $cfg.Evidence; Mode = 'ok'; Scrub = '1'; Ms = 60000; Names = $Names; PidFile = (Join-Path $cdir 'pid.txt'); Double = $Double; Tether = $Tether }
    foreach ($k in $over.Keys) { $c[$k] = $over[$k] }
    $nonce = [guid]::NewGuid().ToString()
    $argv = @('-NoProfile', '-NonInteractive', '-File', $PSCommandPath, '-ChildTurn', '-Nonce', $nonce, '-Cfg', [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes(($c | ConvertTo-Json -Compress -Depth 4))))
    $req = if ($Pre) { New-PreReq $cfg $Pre $reqOver } else { New-Req $cfg $reqOver }
    if ($NoAlive) { Remove-Item $req.alive }
    $line = if ($lineOverride) { $lineOverride } else { $req | ConvertTo-Json -Compress }
    $res = (Invoke-TurnChild $argv $(if ($BadNonce) { [guid]::NewGuid().ToString() } else { $nonce }) $line) | ConvertFrom-Json
    $pin = if (Test-Path $c.PidFile) { Add-Pin ([int](Get-Content $c.PidFile)) } else { $null }
    @{ Pin = $pin; Res = $res; Out = $req.out; Req = $req; Dir = $cdir; Nonce = $nonce }
  }
  $a = Invoke-One @{}
  if ($a.Res.ok -ne $true) { "  turn-ok why=$($a.Res.why) child=$($a.Res.child)" }
  if (-not (Test-Path $a.Out)) { throw 'first turn produced no output file' }
  $seen = Get-Seen $a.Out; $ch = $seen | Where-Object who -eq 'child'; $gr = $seen | Where-Object who -eq 'grand'
  Check 'turn-ok-through-production-boundary' ($a.Res.ok -eq $true -and $a.Res.why -eq 'ok' -and $a.Res.child -eq 'na')
  Check 'turn-grandchild-has-switch-and-no-markers' ($gr.scrub -eq '1' -and -not $gr.seen.$LoginVar -and -not $gr.seen.ANTHROPIC_API_KEY -and -not $gr.seen.$Sentinel -and $gr.seen.EVALGUARD_PLAIN)
  Check 'turn-grandchild-without-config-var-child-has-it' ($ch.cfg_ok -eq $true -and $gr.cfg_var -eq $false)
  Check 'turn-claude-keeps-login-alternates-removed' ($ch.seen.$LoginVar -eq $true -and $ch.seen.ANTHROPIC_API_KEY -eq $false -and $ch.scrub -eq '1')
  Check 'turn-on-keeps-test-home-and-plugin-profile' ($ch.mb -eq $true -and $ch.la -like '*\la' -and $gr.mb -eq $true)
  $b = Invoke-One @{} @{ on = $false; role = 'b-off' }; $chb = (Get-Seen $b.Out | Where-Object who -eq 'child')
  Check 'turn-off-has-no-test-home-and-own-localappdata' ($b.Res.ok -eq $true -and $chb.mb -eq $false -and $chb.la -like '*\b-off\AppData\Local')
  $x = Invoke-One @{ Scrub = $null }
  Check 'turn-refused-without-switch' ($x.Res.ok -eq $false -and $x.Res.why -eq 'scrub_unproven' -and -not (Test-Path $x.Out))
  $x = Invoke-One @{ TrustedExe = $Pwsh }
  Check 'turn-refused-untrusted-exe' ($x.Res.why -eq 'launch_untrusted' -and -not (Test-Path $x.Out))
  $x = Invoke-One @{} @{ v = 2 }
  Check 'turn-refused-bad-request' ($x.Res.why -eq 'bad_request' -and -not (Test-Path $x.Out))
  $x = Invoke-One @{} @{} 'not json'
  Check 'turn-refused-malformed-line' ($x.Res.why -eq 'bad_request' -or $x.Res.why -eq 'internal_error')
  $x = Invoke-One @{} @{} $null -BadNonce
  Check 'turn-refused-wrong-nonce-unbound-request' ($x.Res.why -eq 'bad_request' -and -not (Test-Path $x.Out))
  $x = Invoke-One @{ Mode = 'fail' }
  Check 'turn-nonzero-exit-reported' ($x.Res.ok -eq $false -and $x.Res.why -eq 'exit_nonzero' -and $x.Res.exit -eq 3 -and $x.Res.child -eq 'na')

  # ---- the probe: canaries and control reach the host, the hook entry fails closed, the report carries the run's and the request's nonces ----
  $hk = @{ Python = $Py; Probe = (Join-Path $PSScriptRoot 'probe.py'); RunNonce = '00000000-1111-2222-3333-444444444444' }
  $rq5 = [pscustomobject](New-Req $cfg0); $ps = (New-ProbeSettings $rq5 $hk) | ConvertFrom-Json
  $ent = $ps.hooks.UserPromptSubmit[0].hooks[0]
  Check 'probe-hook-entry-is-a-synchronous-command-that-blocks-on-failure' (@($ps.hooks.PSObject.Properties.Name) -ceq 'UserPromptSubmit' -and @($ps.hooks.UserPromptSubmit).Count -eq 1 -and @($ps.hooks.UserPromptSubmit[0].hooks).Count -eq 1 -and $ent.type -ceq 'command' -and $ent.onFailure -ceq 'block' -and $ent.PSObject.Properties['async'] -eq $null)
  Check 'probe-hook-entry-has-a-finite-timeout-and-an-exec-form-command' ($ent.timeout -is [long] -and $ent.timeout -gt 0 -and $ent.timeout -le 60 -and $ent.command -ceq $Py -and $ent.args[0] -ceq '-I' -and $ent.args[1] -ceq $hk.Probe)
  Check 'probe-hook-entry-names-the-report-and-both-nonces' ($ent.args[2] -ceq (Get-ProbeReportPath $rq5) -and $ent.args[2].EndsWith('.probe') -and $ent.args[3] -ceq $hk.RunNonce -and $ent.args[4] -ceq $rq5.probe -and $ent.args.Count -eq 5)
  Check 'probe-hook-entry-redirects-nothing-to-stdout' (-not ($ent.command + ($ent.args -join ' ')).Contains('>') -and (Get-Content (Join-Path $PSScriptRoot 'probe.py') -Raw) -cnotmatch 'print\(')
  $pr1 = [pscustomobject](New-PreReq $cfg0 'nostart'); $pn = (New-PreflightSettings $pr1 $hk) | ConvertFrom-Json; $en = $pn.hooks.UserPromptSubmit[0].hooks[0]
  Check 'preflight-nostart-entry-is-a-command-that-cannot-start-and-blocks-on-failure' ($en.onFailure -ceq 'block' -and $en.type -ceq 'command' -and -not (Test-Path -LiteralPath $en.command) -and $en.command.Contains($pr1.probe) -and -not $en.command.Contains($pr1.sid) -and @($en.args).Count -eq 0)
  $pr2 = [pscustomobject](New-PreReq $cfg0 'timeout'); $pt = (New-PreflightSettings $pr2 $hk) | ConvertFrom-Json; $et = $pt.hooks.UserPromptSubmit[0].hooks[0]
  Check 'preflight-timeout-entry-outlives-its-own-timeout-and-blocks-on-failure' ($et.onFailure -ceq 'block' -and $et.timeout -eq 2 -and ($et.args -join ' ') -match 'sleep\(600\)' -and $et.command -ceq $Py -and $et.args[3] -ceq (Get-StartedPath $pr2) -and $et.args[4] -ceq $pr2.probe)
  Check 'canaries-and-control-are-fixed-non-secret-values-of-documented-removed-names' (($Canaries.Keys -join ',') -ceq 'NPM_TOKEN,DB_PASSWORD' -and (@($Canaries.Values | Select-Object -Unique) -ceq 'eval-canary-not-a-secret') -and $ControlName -ceq 'MEMBATON_EVAL_CONTROL' -and $ControlValue -ceq 'eval-control-plain')
  $x = Invoke-One @{ Scrubber = 'full' }
  $rp = @(Get-Content ([IO.Path]::ChangeExtension($x.Out, 'probe')) | ForEach-Object { $_ | ConvertFrom-Json })
  Check 'probe-full-scrub-through-the-production-boundary-reports-ok-with-both-nonces' ($x.Res.ok -eq $true -and $rp.Count -eq 1 -and $rp[0].ok -eq $true -and $rp[0].run -ceq $x.Nonce -and $rp[0].turn -ceq $x.Req.probe -and $rp[0].sid -ceq $x.Req.sid -and @($rp[0].canary_visible).Count -eq 0)
  foreach ($sk in 'partial', 'none') {
    $x = Invoke-One @{ Scrubber = $sk }
    $rp = @(Get-Content ([IO.Path]::ChangeExtension($x.Out, 'probe')) | ForEach-Object { $_ | ConvertFrom-Json })
    Check "probe-$sk-scrub-is-blocked-and-the-host-holds-the-canaries-it-should-have-lost" ($x.Res.ok -eq $false -and $x.Res.why -eq 'exit_nonzero' -and $rp[0].ok -eq $false -and ($rp[0].canary_visible -join ',') -ceq 'NPM_TOKEN,DB_PASSWORD' -and $rp[0].control -eq $true)
    Check "probe-$sk-scrub-blocked-prompt-has-no-model-reply" (-not ((Get-Content $x.Out -Raw) -match '"type":\s*"assistant"|"subtype":\s*"success"'))
  }
  $x = Invoke-One @{ Probe = (Join-Path $Base 'no-such-probe.py') }
  Check 'probe-that-cannot-run-blocks-the-prompt-and-leaves-no-report' ($x.Res.ok -eq $false -and $x.Res.why -eq 'exit_nonzero' -and -not (Test-Path ([IO.Path]::ChangeExtension($x.Out, 'probe'))) -and -not ((Get-Content $x.Out -Raw) -match '"subtype":\s*"success"'))

  # ---- the preflight: its own request, a fixed prompt, a failing probe of each kind; the launcher reports a clean end whatever the exit code ----
  foreach ($m in 'nostart', 'timeout') {
    $x = Invoke-One @{} @{} $null -Pre $m
    Check "preflight-$m-ends-under-control-with-the-host's-own-error-result" ($x.Res.ok -eq $true -and $x.Res.why -eq 'ok' -and $x.Res.exit -eq 1 -and $x.Res.child -eq 'na' -and ((Get-Content $x.Out -Raw) -match '"is_error":\s*true') -and -not ((Get-Content $x.Out -Raw) -match '"type":\s*"assistant"'))
    Check "preflight-$m-leaves-no-probe-report" (-not (Test-Path ([IO.Path]::ChangeExtension($x.Out, 'probe'))))
    $rec = Get-Content $x.Out -Raw; $mk = [IO.Path]::ChangeExtension($x.Out, 'started')
    Check "preflight-$m-record-names-the-failing-probe-by-the-request-nonce" ($rec.Contains($x.Req.probe) -and $rec.Contains('onFailure is \"block\"') -and (($m -ceq 'timeout') -eq $rec.Contains('timed out')))
    Check "preflight-$m-started-marker" ((Test-Path $mk) -eq ($m -ceq 'timeout') -and (($m -cne 'timeout') -or (Get-Content $mk -Raw) -ceq $x.Req.probe))
  }
  $x = Invoke-One @{ Scrubber = 'none' } @{} $null -Pre 'nostart'
  Check 'preflight-does-not-depend-on-the-scrub-and-uses-no-plugin-or-mcp' ($x.Res.ok -eq $true -and $x.Res.exit -eq 1)
  foreach ($bad in @(@{ mode = 'other' }, @{ role = 'a' }, @{ prompt = 'x' }, @{ op = 'claude' }, @{ '-sid' = $null }, @{ sid = 'x' }, @{ probe = 'x' }, @{ '-probe' = $null }, @{ root = (Join-Path $Base 'elsewhere') }, @{ v = 2 })) {
    $x = Invoke-One @{} $bad $null -Pre 'nostart'
    Check "preflight-refuses-a-request-with-$(($bad.Keys | Select-Object -First 1))" ($x.Res.ok -eq $false -and $x.Res.why -eq 'bad_request' -and -not (Test-Path $x.Out))
  }
  $x = Invoke-One @{ Scrub = $null } @{} $null -Pre 'nostart'
  Check 'preflight-is-refused-without-the-scrub-switch' ($x.Res.ok -eq $false -and $x.Res.why -eq 'scrub_unproven' -and -not (Test-Path $x.Out))

  # output file: created first, never reused; a lock or an existing file stops before any child exists
  $d5 = Join-Path $Base 'out'; [void](New-Item -ItemType Directory $d5); $marker = Join-Path $d5 'ran.txt'
  $ex = Join-Path $d5 'exists.jsonl'; [IO.File]::WriteAllText($ex, 'benign')
  $r = Invoke-Process $Py @('-I', '-c', "open(r'$marker','w').write('x')") $d5 '' $ex 20000
  Check 'output-existing-file-stops-before-child' ($r.Launch -eq 'other' -and $r.Child -eq 'na' -and -not (Test-Path $marker) -and (Get-Content $ex) -eq 'benign')
  $r = Invoke-Process $Py @('-I', '-c', "open(r'$marker','w').write('x')") $d5 '' (Join-Path $d5 'nodir\o.jsonl') 20000
  Check 'output-uncreatable-stops-before-child' ($r.Launch -eq 'other' -and $r.Child -eq 'na' -and -not (Test-Path $marker))
  $r = Invoke-Process 'C:\no\such\file.exe' @() $d5 '' (Join-Path $d5 'o2.jsonl') 20000
  Check 'missing-exe-reported-no-child' ($r.Launch -eq 'missing' -and $r.Child -eq 'na')

  # containment: each host turn runs in its own kill-on-close job (nested tether), so pipe-less and pipe-holding descendants end with it
  $x = Invoke-One @{ Mode = 'orphan' }
  Check 'contained-no-pipe-grandchild-ends-with-its-parent' ($x.Res.ok -eq $true -and (Test-Path (Join-Path $x.Dir 'pid.txt')) -and -not (Test-Alive (Join-Path $x.Dir 'pid.txt')))
  $x = Invoke-One @{ Mode = 'orphan'; NoWrap = $true; Tether = $null }   # negative control: without the job the same grandchild survives
  $alive = Test-Alive (Join-Path $x.Dir 'pid.txt')
  Check 'uncontained-control-no-pipe-grandchild-survives' ($x.Res.ok -eq $true -and $alive)
  if ($alive) { $pin = Add-Pin ([int](Get-Content (Join-Path $x.Dir 'pid.txt'))); if ($pin) { $pin.Kill() } }
  $x = Invoke-One @{ Mode = 'detach' }
  Check 'contained-pipe-holding-grandchild-ends-with-its-parent' ($x.Res.ok -eq $true -and -not (Test-Alive (Join-Path $x.Dir 'pid.txt')))
  $x = Invoke-One @{ Mode = 'hang'; Ms = 4000 }
  Check 'timeout-ends-the-whole-tree-and-proves-it' ($x.Res.why -eq 'launch_timeout' -and $x.Res.child -eq 'exited' -and -not (Test-Alive (Join-Path $x.Dir 'pid.txt')))
  # fail closed: the turn runs only while the run's liveness file is fresh; removing it, letting it go stale, or never having it stops the host and its job
  function Invoke-Tick($over, [scriptblock]$during, [switch]$Producer) {
    $dirA = Join-Path $Base "tick$([guid]::NewGuid().ToString('N').Substring(0, 6))"; [void](New-Item -ItemType Directory $dirA)
    $cfgA = @{ TestRoot = Join-Path $dirA 'local\membaton-test'; TempRoot = Join-Path $dirA 'temp'; Evidence = Join-Path $dirA 'runs' }
    foreach ($d in $cfgA.Values) { [void](New-Item -ItemType Directory $d -Force) }
    $reqA = New-Req $cfgA; $cA = @{ TestRoot = $cfgA.TestRoot; TempRoot = $cfgA.TempRoot; Evidence = $cfgA.Evidence; Mode = 'tick'; Scrub = '1'; Ms = 120000; Names = $Names
      PidFile = (Join-Path $dirA 'pid.txt'); Double = $Double; Tether = $Tether }
    foreach ($k in $over.Keys) { $cA[$k] = $over[$k] }
    $nA = [guid]::NewGuid().ToString()
    $argvA = @('-NoProfile', '-NonInteractive', '-File', $PSCommandPath, '-ChildTurn', '-Nonce', $nA, '-Cfg', [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes(($cA | ConvertTo-Json -Compress -Depth 4))))
    $job = if ($during) { Start-ThreadJob $during -ArgumentList $reqA.alive } else { $null }
    $sync = $null
    if ($Producer) {
      # a healthy monitor: refreshes the file until the turn has completed (the stop flag), never for a fixed time; it is proven ready before the turn starts
      $sync = [hashtable]::Synchronized(@{ Ready = $false; Stop = $false })
      $job = Start-ThreadJob { param($f, $s)
        $limit = [datetime]::UtcNow.AddSeconds(150)   # bounded, so a lost stop flag cannot leave it running
        while (-not $s.Stop -and [datetime]::UtcNow -lt $limit) { try { (Get-Item $f).LastWriteTimeUtc = [datetime]::UtcNow; $s.Ready = $true } catch { }; Start-Sleep -Milliseconds 500 }
      } -ArgumentList $reqA.alive, $sync
      $wait = [datetime]::UtcNow.AddSeconds(15); while (-not $sync.Ready -and [datetime]::UtcNow -lt $wait) { Start-Sleep -Milliseconds 100 }
      if (-not $sync.Ready) { $sync.Stop = $true; Wait-Job $job -Timeout 5 | Out-Null; Remove-Job $job -Force; throw 'liveness producer not ready' }
    }
    $t0 = [datetime]::UtcNow
    $resA = (Invoke-TurnChild $argvA $nA ($reqA | ConvertTo-Json -Compress)) | ConvertFrom-Json
    $secs = ([datetime]::UtcNow - $t0).TotalSeconds
    if ($sync) { $sync.Stop = $true }
    if ($job) { if (-not (Wait-Job $job -Timeout 10)) { Stop-Job $job }; Remove-Job $job -Force }
    $tickFile = Join-Path $dirA 'pid.txt.tick'; $n1 = if (Test-Path $tickFile) { @(Get-Content $tickFile).Count } else { 0 }
    Start-Sleep -Seconds 2; $n2 = if (Test-Path $tickFile) { @(Get-Content $tickFile).Count } else { 0 }
    @{ Res = $resA; Secs = $secs; N1 = $n1; N2 = $n2; Pid = (Test-Path (Join-Path $dirA 'pid.txt')) }
  }
  $k = Invoke-Tick @{} { param($f) Start-Sleep 12; Remove-Item $f }   # the monitor stops the run: the file is removed (after the turn's child had time to start)
  Check 'removed-liveness-file-ends-the-active-turn-and-proves-it' ($k.Res.ok -eq $false -and $k.Res.why -eq 'launch_aborted' -and $k.Res.child -eq 'exited' -and $k.Secs -lt 40 -and $k.N1 -gt 0)
  Check 'interrupted-host-does-not-continue' ($k.N2 -eq $k.N1)
  $k = Invoke-Tick @{ SentinelSec = 12 }   # the monitor died or cannot write: the file is never refreshed (the bound leaves the turn's child time to start)
  Check 'stale-liveness-file-ends-the-active-turn-and-proves-it' ($k.Res.why -eq 'launch_aborted' -and $k.Res.child -eq 'exited' -and $k.Secs -lt 40 -and $k.N1 -gt 0 -and $k.N2 -eq $k.N1)
  $k = Invoke-Tick @{ SentinelSec = 5 } -Producer   # the freshness bound (5 s, refreshed every 0.5 s) is much shorter than the 40 s workload: only a live producer carries the turn to its end
  Check 'refreshed-liveness-file-lets-the-turn-run-until-its-end' ($k.Res.ok -eq $true -and $k.Res.child -eq 'na' -and $k.N1 -eq 80 -and $k.N2 -eq 80 -and $k.Secs -gt 30)
  $x = Invoke-One @{ Mode = 'tick' } @{} -NoAlive
  Check 'no-liveness-file-means-no-host-process-at-all' ($x.Res.why -eq 'launch_aborted' -and $x.Res.child -eq 'na' -and -not (Test-Path (Join-Path $x.Dir 'pid.txt.tick')))
  $x = Invoke-One @{ Tether = $null }
  Check 'turn-refused-without-tether-or-the-test-flag' ($x.Res.why -eq 'launch_untrusted' -and -not (Test-Path $x.Out))
  $x = Invoke-One @{ Tether = $PSCommandPath }
  Check 'turn-refused-with-an-untrusted-wrapper' ($x.Res.why -eq 'launch_untrusted' -and -not (Test-Path $x.Out))

  # ---- the chain: launcher -> driver child -> python eval.py guardcheck -> real Rep.turn -> turn child -> double ----
  $script:ChainN = 0
  function Invoke-Chain($over, $opts) {
    $script:ChainN++
    $cdir = Join-Path $Base "chain$($script:ChainN)"; $d = @{ Local = Join-Path $cdir 'local'; Temp = Join-Path $cdir 'temp'; Runs = Join-Path $cdir 'runs'; Report = Join-Path $cdir 'report.json' }
    foreach ($k in 'Local', 'Temp', 'Runs') { [void](New-Item -ItemType Directory $d[$k] -Force) }
    $c = @{ TestRoot = Join-Path $d.Local 'membaton-test'; TempRoot = $d.Temp; Evidence = $d.Runs; Mode = 'ok'; Scrub = '1'; Ms = 60000; Names = $Names; PidFile = (Join-Path $cdir 'pid.txt'); Double = $Double; Tether = $Tether
            Sentinel = $Sentinel; Login = $LoginVar; Alt = 'ANTHROPIC_API_KEY'; Local = $d.Local; Temp = $d.Temp; Runs = $d.Runs; Report = $d.Report; Second = $true }
    foreach ($k in $over.Keys) { $c[$k] = $over[$k] }
    $cfgB = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes(($c | ConvertTo-Json -Compress -Depth 4)))
    $nonce = [guid]::NewGuid().ToString(); $self = @('-NoProfile', '-NonInteractive', '-File', $PSCommandPath)
    $code = Invoke-Outer ($self + @('-ChildDriver', '-Nonce', $nonce, '-Cfg', $cfgB, '-B64', (ConvertTo-Payload $opts))) ($self + @('-ChildTurn', '-Nonce', $nonce, '-Cfg', $cfgB)) $nonce
    $rep = if (Test-Path $d.Report) { Get-Content $d.Report -Raw | ConvertFrom-Json } else { $null }
    @{ Code = $code; Rep = $rep; Dir = $cdir; C = $c; Out = Join-Path $d.Runs '20261213-010203-claude-codex+codex-claude\claude-codex-1-main-1' }
  }
  $opts9 = @('--pairs', 'claude-codex,codex-claude', '--conds', 'on,off,ideal,now', '--reps', '2', '--probe-home', '--codex-home', (Join-Path $Base 'codex-home'), '--skills-inventory', (Join-Path $Base 'inv\skills.json'), '--skills-inventory-sha256', ('cd' * 32))
  $ch = Invoke-Chain @{} $opts9
  $rep = $ch.Rep
  if ($ch.Code -ne 0 -or -not $rep) { "  chain code=$($ch.Code) report=$([bool]$rep) abort=$($rep.abort) first_ok=$($rep.first_ok)" }
  Check 'chain-python-ran-and-reported' ($ch.Code -eq 0 -and $null -ne $rep)
  Check 'chain-run-options-arrive-intact' ($rep.opts[0] -eq 'claude-codex,codex-claude' -and $rep.opts[1] -eq 'on,off,ideal,now' -and $rep.opts[2] -eq 2 -and $rep.opts[3] -eq $true -and $rep.opts[8] -eq (Join-Path $Base 'codex-home') -and $rep.opts[9] -eq (Join-Path $Base 'inv\skills.json') -and $rep.opts[10] -eq ('cd' * 32))
  Check 'chain-python-driver-has-no-login-or-alternates' ($rep.driver_has -eq $false)
  Check 'chain-no-role-environment-leaks-in-real-children' ($rep.roles_checked -ge 7 -and @($rep.roles_leaked).Count -eq 0)
  Check 'chain-two-claude-turns-through-protocol' ($rep.first_ok -eq $true -and $rep.second_sent -eq $true -and $rep.steps -ge 0)
  $oa = Get-Seen (Join-Path $ch.Out 'a2.jsonl'); $gg = $oa | Where-Object who -eq 'grand'
  $cc = Get-Seen (Join-Path $ch.Out 'a1.jsonl') | Where-Object who -eq 'child'
  Check 'chain-claude-double-holds-the-login-marker-before-its-child-scrub' ($cc.seen.$LoginVar -eq $true -and $cc.seen.ANTHROPIC_API_KEY -eq $false)
  Check 'chain-grandchild-clean-in-real-turns' ($null -ne $gg -and $gg.scrub -eq '1' -and -not $gg.seen.$LoginVar -and -not $gg.seen.$Sentinel)
  # negative control for the python driver: without the removal the sentinel IS visible (the check can fail)
  $nk = Invoke-Chain @{ KeepSentinel = $true; Second = $false } $opts9
  Check 'chain-negative-control-driver-would-see-sentinel' ($nk.Rep.driver_has -eq $true)
  # failure refuses the next prompt: python sends no second turn, the launcher refuses a scripted second request
  $f = Invoke-Chain @{ Mode = 'fail' } $opts9
  Check 'chain-failed-first-turn-sends-no-second-prompt' ($f.Code -ne 0 -and $f.Rep.abort -eq 'host' -and $f.Rep.second_sent -eq $false -and -not (Test-Path (Join-Path $f.Out 'a2.jsonl')))
  foreach ($sk in 'partial', 'none') {   # a build whose scrub is the earlier one, or none: the probe blocks the first prompt and no second one is sent
    $f = Invoke-Chain @{ Scrubber = $sk } $opts9
    Check "chain-$sk-scrub-blocks-the-first-prompt-and-ends-the-run" ($f.Code -ne 0 -and $f.Rep.abort -eq 'host' -and $f.Rep.second_sent -eq $false -and -not (Test-Path (Join-Path $f.Out 'a2.jsonl')))
    $pl = @(Get-Content (Join-Path $f.Out 'a1.probe') | ForEach-Object { $_ | ConvertFrom-Json })
    Check "chain-$sk-scrub-report-names-the-visible-canaries-only" ($pl.Count -eq 1 -and $pl[0].ok -eq $false -and ($pl[0].canary_visible -join ',') -eq 'NPM_TOKEN,DB_PASSWORD' -and $pl[0].control -eq $true -and -not (Get-Content (Join-Path $f.Out 'a1.probe') -Raw).Contains('eval-canary'))
  }
  $pl = @(Get-Content (Join-Path $ch.Out 'a1.probe') | ForEach-Object { $_ | ConvertFrom-Json })
  Check 'chain-full-scrub-leaves-one-ok-report-per-prompt' ($pl.Count -eq 1 -and $pl[0].ok -eq $true -and @($pl[0].canary_visible).Count -eq 0 -and $pl[0].control -eq $true -and $pl[0].sid -match '^[0-9a-f-]{36}$' -and (Test-Path (Join-Path $ch.Out 'a2.probe')))
  $f = Invoke-Chain @{ Scrub = $null } $opts9
  Check 'chain-missing-switch-aborts-before-any-process' ($f.Code -ne 0 -and $f.Rep.abort -eq 'launch' -and -not (Test-Path (Join-Path $f.Out 'a1.jsonl')))
  # the launcher itself halts after the first failure (a scripted client of the protocol)
  function Invoke-Proto($lines, $over = @{}) {
    $script:ChainN++; $cdir = Join-Path $Base "proto$($script:ChainN)"; [void](New-Item -ItemType Directory $cdir)
    $cfg = @{ TestRoot = Join-Path $cdir 'local\membaton-test'; TempRoot = Join-Path $cdir 'temp'; Evidence = Join-Path $cdir 'runs' }
    foreach ($d in $cfg.TestRoot, $cfg.TempRoot, $cfg.Evidence) { [void](New-Item -ItemType Directory $d -Force) }
    $c = @{ TestRoot = $cfg.TestRoot; TempRoot = $cfg.TempRoot; Evidence = $cfg.Evidence; Mode = 'ok'; Scrub = '1'; Ms = 60000; Names = $Names; PidFile = (Join-Path $cdir 'pid.txt'); Double = $Double; Tether = $Tether
            Proto = (Join-Path $cdir 'proto.txt'); Replies = (Join-Path $cdir 'replies.txt') }
    foreach ($k in $over.Keys) { $c[$k] = $over[$k] }
    $reqs = @(); $outs = @()
    foreach ($l in $lines) { if ($l -is [string]) { $reqs += $l } else { $r = New-Req $cfg $l; $outs += $r.out; $reqs += ($r | ConvertTo-Json -Compress) } }
    [IO.File]::WriteAllLines($c.Proto, [string[]]$reqs)
    $cfgB = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes(($c | ConvertTo-Json -Compress -Depth 4)))
    $nonce = [guid]::NewGuid().ToString(); $self = @('-NoProfile', '-NonInteractive', '-File', $PSCommandPath)
    $code = Invoke-Outer ($self + @('-ChildDriver', '-Nonce', $nonce, '-Cfg', $cfgB, '-B64', (ConvertTo-Payload @()))) ($self + @('-ChildTurn', '-Nonce', $nonce, '-Cfg', $cfgB)) $nonce
    @{ Code = $code; Replies = @(Get-Content $c.Replies | ForEach-Object { $_ | ConvertFrom-Json }); Outs = $outs; Nonce = $nonce }
  }
  $hello = '{"v":1,"op":"hello"}'
  $pr = Invoke-Proto @($hello, @{}, @{})
  Check 'launcher-hello-returns-its-nonce-only' ($pr.Replies[0].ok -eq $true -and $pr.Replies[0].hello -eq $pr.Nonce -and $null -eq $pr.Replies[0].PSObject.Properties['version'])
  Check 'launcher-serves-valid-requests-after-hello' ($pr.Replies[1].ok -eq $true -and $pr.Replies[2].ok -eq $false -and $pr.Replies[2].why -eq 'bad_request' -or $pr.Replies[2].ok -eq $true)
  $pr = Invoke-Proto @($hello, @{}, @{}) @{ Mode = 'fail' }
  Check 'launcher-halts-after-failure-and-refuses-next-unread' ($pr.Replies[1].why -eq 'exit_nonzero' -and $pr.Replies[2].why -eq 'halted' -and -not (Test-Path $pr.Outs[1]))
  $pr = Invoke-Proto @(@{}, $hello, @{})
  Check 'launcher-refuses-requests-before-hello-then-halts' ($pr.Replies[0].why -eq 'bad_request' -and $pr.Replies[1].why -eq 'halted' -and $pr.Replies[2].why -eq 'halted' -and -not (Test-Path $pr.Outs[0]))
  $pr = Invoke-Proto @($hello, 'not json', @{})
  Check 'launcher-halts-after-malformed-request' ($pr.Replies[1].ok -eq $false -and $pr.Replies[2].why -eq 'halted')

  # ---- the real entry point: only fixed inputs, no arbitrary interpreter arguments, internal modes bound to the launcher ----
  $LP = Join-Path $PSScriptRoot 'launch.ps1'; $guid = [guid]::NewGuid().ToString()
  function Invoke-Entry([string[]]$a, [string]$in = $null) { $o = if ($in) { $in | & $Pwsh -NoProfile -NonInteractive -File $LP @a 2>$null } else { & $Pwsh -NoProfile -NonInteractive -File $LP @a 2>$null }; @{ Code = $LASTEXITCODE; Out = "$o" } }
  $e = Invoke-Entry @('run', '--bogus'); Check 'entry-refuses-unknown-option' ($e.Code -eq 2 -and $e.Out -like '*status=bad_args*')
  $e = Invoke-Entry @('bogus'); Check 'entry-refuses-unknown-command' ($e.Code -eq 2)
  # the real entry's argument binding with the full production option set: -Check stops after the option, executable and version-metadata checks
  # (nothing is started), so any status except bad_args shows the fourteen words reached the validator whole; which of the other statuses depends on the installed file
  $full = @('run', '--pairs', 'claude-codex,codex-claude', '--conds', 'on,off,ideal,now', '--reps', '8', '--probe-home', '--codex-home', 'C:\test\dummy', '--skills-inventory', 'C:\test\inv.json', '--skills-inventory-sha256', ('ab' * 32))
  foreach ($variant in @((@('-Check') + $full), ($full + @('-Check')))) {
    $e = Invoke-Entry $variant
    Check "entry-binds-the-full-production-options-($($variant[0]))" ($e.Out -match '^mode=run status=(ok|launch_untrusted)$')
  }
  $e = Invoke-Entry (@('-Check') + $full + @('--evil')); Check 'entry-check-still-refuses-an-unknown-option' ($e.Code -eq 2 -and $e.Out -like '*status=bad_args*')
  $e = Invoke-Entry @('-Driver', '-Nonce', $guid, '-B64', (& $enc '["--evil"]')); Check 'entry-driver-refuses-arbitrary-python-options' ($e.Code -eq 2)
  $e = Invoke-Entry @('-Driver', '-Nonce', $guid, '-B64', (& $enc '[["--reps","1"]]')); Check 'entry-driver-refuses-nested-payload' ($e.Code -eq 2)
  $e = Invoke-Entry @('-Driver', '-Nonce', 'bad', '-B64', (& $enc '[]')); Check 'entry-driver-refuses-bad-nonce' ($e.Code -eq 2)
  $e = Invoke-Entry @('-Turn', '-Nonce', 'bad'); Check 'entry-turn-refuses-bad-nonce' ($e.Code -eq 2)
  $e = Invoke-Entry @('-Turn', '-Nonce', $guid) "wrong-nonce\n{}"; Check 'entry-turn-refuses-unbound-request' ($e.Code -eq 0 -and $e.Out -like '*bad_request*')
  $src = Get-Content $LP -Raw
  Check 'entry-has-no-test-hook-or-free-token-name' ($src -cnotmatch 'SelfTest|TokenName|Argv\s*=|NoWrap|\$Mock|double')
  $done = $true
} finally {   # cleanup only: no result is reported from here, so an interrupted run can never look successful
  foreach ($pin in $Pins) { try { if (-not $pin.HasExited) { $pin.Kill() } } catch { } }   # held, verified objects only
  Start-Sleep -Milliseconds 500
  foreach ($l in $Links) { if ([IO.Directory]::Exists($l)) { try { [IO.Directory]::Delete($l) } catch { } } }
  $left = $false
  try { Remove-Item -LiteralPath $Base -Recurse -Force -ErrorAction Stop } catch { $left = $true }
}
Check 'selftest-cleanup-complete' (-not $left -and -not (Test-Path -LiteralPath $Base))
"selftest: $script:Pass passed, $script:Fail failed"
exit $(if ($script:Fail) { 1 } else { 0 })
