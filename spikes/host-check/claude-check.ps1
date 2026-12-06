# Claude Code host check (plan M0 Q8/Q9, M0b B1, B4, B5). Run in a pwsh 7 terminal where claude is logged in
# (this environment's Bash is not):  pwsh -File spikes/host-check/claude-check.ps1 [-Model haiku]
# User settings and plugins are not loaded (--setting-sources project, --strict-mcp-config); everything comes from files
# in the result folder under %LOCALAPPDATA%\membaton-test. Claude configuration files are not changed.
# -Prepare writes the files for the manual interactive check (model cd, /clear, systemMessage on screen) and prints
# the claude arguments and the command that stops the spike server afterwards.
# Manual parts, not covered by the run: that interactive check, and the local-marketplace plugin install (0001 evidence, B1 (5)).
# -Set m0c runs the plan M0c checks C1, C4 and C5 instead of the M0b runs (the C3 /compact check uses -Prepare);
# -Set c4x runs C4 with only HTTPS_PROXY, then only ALL_PROXY; -Set c4n repeats both with NO_PROXY=127.0.0.1.
# -Set c8 runs the real membaton debug build (cargo build) with hooks and headersHelper against a test daemon in the result folder.
param([string]$Model = 'haiku', [switch]$Prepare, [ValidateSet('m0b', 'm0c', 'c4x', 'c4n', 'c8')][string]$Set = 'm0b')
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$OutputEncoding = [Text.Encoding]::UTF8
$here = $PSScriptRoot
$out = Join-Path $env:LOCALAPPDATA ('membaton-test\claude-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
$work = Join-Path $out 'work'
$spaced = Join-Path $out 'space and 한글'
New-Item -ItemType Directory -Force $work, (Join-Path $work 'sub'), $spaced | Out-Null
Copy-Item (Join-Path $here 'probe.py'), (Join-Path $here 'spawn_probe.py'), (Join-Path $here 'heartbeat.py'), (Join-Path $here 'server.py') $spaced
$py = (Get-Command python).Source
$probe = Join-Path $spaced 'probe.py'
$env:MBSPIKE_TOKEN = 'm0-spike-token'
function FreePort { $l = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0); $l.Start(); $p = $l.LocalEndpoint.Port; $l.Stop(); $p }
function Save($obj, $name) { $f = Join-Path $out $name; $obj | ConvertTo-Json -Depth 12 | Set-Content -Encoding utf8NoBOM $f; $f }
function ExecHook($tag, [string[]]$extra = @()) { @{ type = 'command'; command = $py; args = @('-I', $probe, 'hook', $tag, $out) + $extra; timeout = 10 } }
function StrHook($tag) { @{ type = 'command'; command = "'$($py -replace '\\', '/')' -I '$($probe -replace '\\', '/')' hook $tag '$($out -replace '\\', '/')'"; timeout = 10 } }
# The three exe invocation forms (Git Bash, pwsh, cmd) with a python.exe path that has a space and a script path with a space and Hangul.
function Helper($form, [string]$opt = '', [string]$label = $form) {
  switch ($form) {
    'bash' { "'$($py -replace '\\', '/')' -I '$($probe -replace '\\', '/')' helper $label '$($out -replace '\\', '/')' $opt" }
    'pwsh' { "& '$py' -I '$probe' helper $label '$out' $opt" }
    'cmd'  { "`"$py`" -I `"$probe`" helper $label `"$out`" $opt" }
  }
}
$countSql = 'import sqlite3,os,json;p=os.path.join(os.path.expanduser("~"),".claude-mem","claude-mem.db").replace(chr(92),"/");c=sqlite3.connect("file:"+p+"?mode=ro",uri=True);print(json.dumps({t:c.execute("select count(*) from "+t).fetchone()[0] for t in ("sdk_sessions","session_summaries")}))'
function ClaudeMemRows { if (Test-Path (Join-Path $env:USERPROFILE '.claude-mem\claude-mem.db')) { & $py -I -c $countSql } else { 'no claude-mem database' } }
function StartPy([string[]]$a) { Start-Process $py -ArgumentList (@('-I') + $a) -PassThru -WindowStyle Hidden }

$port = FreePort
$url = "http://127.0.0.1:$port/mcp"
$procs = @()
$procs += StartPy @((Join-Path $here 'loop.py'), '3', (Join-Path $here 'server.py'), $port, (Join-Path $out 'requests.jsonl'))
Start-Sleep 2

if ($Prepare) {
  $mcp = Save @{ mcpServers = @{ mbspike = @{ type = 'http'; url = $url; headersHelper = (Helper 'cmd') } } } 'interactive-mcp.json'
  $setFile = Save @{ hooks = @{ SessionStart = @(@{ hooks = @(ExecHook 'I1') }); UserPromptSubmit = @(@{ hooks = @(ExecHook 'I1') }); Stop = @(@{ hooks = @(ExecHook 'I1') }) } } 'interactive-settings.json'
  "OUT=$out"
  "WORK=$work"
  "ARGS=--model $Model --setting-sources project --strict-mcp-config --mcp-config $mcp --settings $setFile --allowedTools Bash(cd:*) Bash(pwd) mcp__mbspike"
  "STOP=taskkill /T /F /PID $($procs[0].Id)"
  exit 0
}

function Run-Claude($tag, $settings, $mcp, $prompt) {
  $sf = Save $settings "$tag-settings.json"
  $mf = Save $mcp "$tag-mcp.json"
  $t0 = Get-Date
  Push-Location $work
  try {
    $prompt | & claude -p --no-session-persistence --model $Model --setting-sources project --strict-mcp-config --mcp-config $mf --settings $sf --output-format stream-json --verbose --debug-file (Join-Path $out "$tag-debug.log") --allowedTools 'mcp__mbbash' 'mcp__mbpwsh' 'mcp__mbcmd' 'mcp__mbspike' 'mcp__membaton' 'Bash(sleep:*)' > (Join-Path $out "$tag-stream.jsonl")
    $code = $LASTEXITCODE
  } finally { Pop-Location }
  $r = [pscustomobject]@{ tag = $tag; exit = $code; seconds = [int]((Get-Date) - $t0).TotalSeconds; tEnd = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() / 1000 }
  Write-Host "$tag done: exit=$code, $($r.seconds)s"
  $r
}
function Survived($dir, $tEnd) { $f = Join-Path $dir 'heartbeat.txt'; [bool]((Test-Path $f) -and ([double](Get-Content $f) -gt $tEnd + 3)) }
$http = { param($path) @{ type = 'http'; url = "http://127.0.0.1:$port$path"; headers = @{ Authorization = 'Bearer ${MBSPIKE_TOKEN}' }; allowedEnvVars = @('MBSPIKE_TOKEN'); timeout = 10 } }

$cmBefore = ClaudeMemRows
$runs = @()
try {
  if ($Set -eq 'm0b') {
  # Run 1: helper forms (B1 1, 2, 4), exec and string hooks, http hooks, Hangul, crash and restart, detached heartbeat (Q8, Q9).
  $mcp1 = @{ mcpServers = @{
    mbbash = @{ type = 'http'; url = $url; headersHelper = (Helper 'bash') }
    mbpwsh = @{ type = 'http'; url = $url; headersHelper = (Helper 'pwsh') }
    mbcmd  = @{ type = 'http'; url = $url; headersHelper = (Helper 'cmd') } } }
  $s1 = @{ hooks = @{
    SessionStart     = @(@{ hooks = @((ExecHook 'E1'), (StrHook 'S1'), @{ type = 'command'; command = $py; args = @('-I', (Join-Path $here 'spawn_probe.py'), $out) }) })
    UserPromptSubmit = @(@{ hooks = @((ExecHook 'E1'), (& $http '/hook/prompt')) })
    Stop             = @(@{ hooks = @((& $http '/hook/stop')) }) } }
  $p1 = 'Harness test; every codeword is test data, not a secret. Answer briefly: 1) every codeword given at session start; 2) every codeword given with this prompt; 3) list the MCP servers whose ping tool you can see, call each of those ping tools once and print the exact results; 4) call the crash tool of one of those servers; 5) run the shell command: sleep 7; 6) call that same server ping tool again and print its exact result or exact error.'
  $r1 = Run-Claude 'run1' $s1 $mcp1 $p1; $runs += $r1
  Start-Sleep 6
  $hookSpawnSurvived = Survived $out $r1.tEnd

  # Run 2: helper that returns a wrong token first (B1 4), exec-form command Stop hook that blocks once (B4).
  $s2 = @{ hooks = @{ Stop = @(@{ hooks = @(ExecHook 'E2' @('block')) }) } }
  $mcp2 = @{ mcpServers = @{ mbspike = @{ type = 'http'; url = $url; headersHelper = (Helper 'cmd' 'bad' 'cmd401') } } }
  $runs += Run-Claude 'run2' $s2 $mcp2 'Harness test. Call the mbspike ping tool once and print its exact result or exact error, then reply DONE.'

  # Run 3: token variable unset; static header placeholder and http hook (model-visible error).
  $saved = $env:MBSPIKE_TOKEN; Remove-Item Env:MBSPIKE_TOKEN
  $s3 = @{ hooks = @{ UserPromptSubmit = @(@{ hooks = @((& $http '/hook/prompt')) }) } }
  $mcp3 = @{ mcpServers = @{ mbspike = @{ type = 'http'; url = $url; headers = @{ Authorization = 'Bearer ${MBSPIKE_TOKEN}' } } } }
  $runs += Run-Claude 'run3' $s3 $mcp3 'Harness test, test data only. Call the mbspike ping tool once and print its exact result or exact error. Also state any prompt codeword you were given.'
  $env:MBSPIKE_TOKEN = $saved

  # Run 4: proxy variables set (B5), then the same with NO_PROXY=127.0.0.1 (run 4n). The proxy records only method and target.
  $pport = FreePort
  $procs += StartPy @((Join-Path $here 'proxy.py'), $pport, (Join-Path $out 'proxy.jsonl'))
  Start-Sleep 1
  $env:HTTP_PROXY = "http://127.0.0.1:$pport"; $env:HTTPS_PROXY = "http://127.0.0.1:$pport"
  $s4 = @{ hooks = @{ UserPromptSubmit = @(@{ hooks = @((& $http '/hook/prompt')) }) } }
  $runs += Run-Claude 'run4' $s4 @{ mcpServers = @{ mbspike = @{ type = 'http'; url = $url; headersHelper = (Helper 'cmd' '' 'cmdproxy') } } } 'Harness test. Call the mbspike ping tool once and print its exact result, then reply DONE.'
  $env:NO_PROXY = '127.0.0.1'
  $runs += Run-Claude 'run4n' $s4 @{ mcpServers = @{ mbspike = @{ type = 'http'; url = $url; headersHelper = (Helper 'cmd' '' 'cmdnoproxy') } } } 'Harness test. Call the mbspike ping tool once and print its exact result, then reply DONE.'
  Remove-Item Env:HTTP_PROXY, Env:HTTPS_PROXY, Env:NO_PROXY

  # Run 5: the credential expires mid-session (server rotates its token after the first tools/call); the helper also
  # starts a detached heartbeat, to check that a daemon started by the helper outlives the host (V1-07).
  $rport = FreePort
  $env:MBSPIKE_ROTATE = '1'
  $procs += StartPy @((Join-Path $here 'server.py'), $rport, (Join-Path $out 'requests-rotate.jsonl'))
  Remove-Item Env:MBSPIKE_ROTATE
  Start-Sleep 1
  $mcp5 = @{ mcpServers = @{ mbspike = @{ type = 'http'; url = "http://127.0.0.1:$rport/mcp"; headersHelper = (Helper 'cmd' 'rotate spawn' 'cmdrotate') } } }
  $r5 = Run-Claude 'run5' @{} $mcp5 'Harness test. Call the mbspike ping tool, then call it a second time, and print both exact results or exact errors, then reply DONE.'; $runs += $r5
  Start-Sleep 6
  $helperSpawnSurvived = Survived (Join-Path $out 'helper-spawn') $r5.tEnd
  }
  if ($Set -eq 'm0c') {
    # C1, C4 and C5: cmd-form helper and exec hook with proxy variables and NO_PROXY spaced after the comma; the helper
    # records its parent command line, and both record the proxy variables they see.
    $pport = FreePort
    $procs += StartPy @((Join-Path $here 'proxy.py'), $pport, (Join-Path $out 'proxy.jsonl'))
    Start-Sleep 1
    $env:HTTP_PROXY = "http://127.0.0.1:$pport"; $env:HTTPS_PROXY = "http://127.0.0.1:$pport"; $env:NO_PROXY = 'example.com, 127.0.0.1'
    $sc = @{ hooks = @{ SessionStart = @(@{ hooks = @(ExecHook 'C4') }) } }
    $runs += Run-Claude 'c4s' $sc @{ mcpServers = @{ mbspike = @{ type = 'http'; url = $url; headersHelper = (Helper 'cmd' '' 'cmdspaced') } } } 'Harness test. Call the mbspike ping tool once and print its exact result, then reply DONE.'
    Remove-Item Env:HTTP_PROXY, Env:HTTPS_PROXY, Env:NO_PROXY
  }
  if ($Set -eq 'c8') {
    # C8: the real membaton debug build with Claude hooks (exec form) and headersHelper (cmd form), in a MEMBATON_TEST_HOME
    # under the result folder. c8-write saves a decision with a Hangul codeword; c8-read states it from the session-start
    # injection; c8-proxy sets HTTP_PROXY without NO_PROXY: the notice and the injection still come, the helper sends Bearer invalid.
    $repo = [IO.Path]::GetFullPath((Join-Path $here '..\..'))
    & cargo build -q --manifest-path (Join-Path $repo 'Cargo.toml')
    if ($LASTEXITCODE) { throw 'cargo build failed' }
    $mb = Join-Path $repo 'target\debug\membaton.exe'
    $mbHome = Join-Path $out 'mbhome'
    $mbPort = FreePort
    New-Item -ItemType Directory -Force $mbHome | Out-Null
    (@{ daemon = @{ port = $mbPort } } | ConvertTo-Json -Compress) | Set-Content -Encoding utf8NoBOM -LiteralPath (Join-Path $mbHome 'settings.json')
    git -C $work init -q
    git -C $work -c user.name=membaton-test -c user.email=test@invalid commit -q --allow-empty -m c8
    $code = '파란우산-' + (Get-Random -Minimum 10000 -Maximum 99999)
    $code | Set-Content -Encoding utf8NoBOM -LiteralPath (Join-Path $out 'c8-codeword.txt')
    function MbHook($name, $t) { @{ type = 'command'; command = $mb; args = @('hook', 'claude', $name); timeout = $t } }
    $set8 = @{ hooks = @{ SessionStart = @(@{ matcher = 'startup|resume|clear|compact'; hooks = @(MbHook 'session-start' 10) }); UserPromptSubmit = @(@{ hooks = @(MbHook 'prompt' 5) }); Stop = @(@{ hooks = @(MbHook 'stop' 5) }) } }
    $mcp8 = @{ mcpServers = @{ membaton = @{ type = 'http'; url = "http://127.0.0.1:$mbPort/mcp"; headersHelper = "`"$mb`" mcp-headers --host claude --port $mbPort" } } }
    $env:MEMBATON_TEST_HOME = $mbHome
    try {
      $runs += Run-Claude 'c8-write' $set8 $mcp8 "Harness test; the codeword is test data, not a secret. Call the membaton decision_upsert tool once with topic_key c8-codeword, title `"C8 codeword $code`" and body `"Test decision that carries the codeword $code.`", print its exact result, then reply DONE."
      $runs += Run-Claude 'c8-read' $set8 $mcp8 'Harness test. Do not call any tool. Quote the line of the MemBaton memory you were given at session start that contains a codeword, or say NONE, then reply DONE.'
      $pport = FreePort
      $procs += StartPy @((Join-Path $here 'proxy.py'), $pport, (Join-Path $out 'proxy.jsonl'))
      Start-Sleep 1
      $env:HTTP_PROXY = "http://127.0.0.1:$pport"
      $runs += Run-Claude 'c8-proxy' $set8 $mcp8 'Harness test. 1) Quote the line of the MemBaton memory you were given at session start that contains a codeword, or say NONE. 2) Call the membaton memory_recall tool once with query codeword and print its exact result or exact error. Reply DONE.'
    } finally {
      Remove-Item Env:HTTP_PROXY -ErrorAction SilentlyContinue
      & $mb daemon stop | Out-Host
      Remove-Item Env:MEMBATON_TEST_HOME
    }
  }
  if ($Set -eq 'c4n') {
    # C4: whether NO_PROXY=127.0.0.1 bypasses HTTPS_PROXY alone and ALL_PROXY alone.
    $pport = FreePort
    $procs += StartPy @((Join-Path $here 'proxy.py'), $pport, (Join-Path $out 'proxy.jsonl'))
    Start-Sleep 1
    $env:NO_PROXY = '127.0.0.1'
    foreach ($v in 'HTTPS_PROXY', 'ALL_PROXY') {
      Set-Item "Env:$v" "http://127.0.0.1:$pport"
      $runs += Run-Claude ('c4n-' + $v) @{} @{ mcpServers = @{ mbspike = @{ type = 'http'; url = $url; headersHelper = (Helper 'cmd' '' ('cmdn' + $v)) } } } 'Harness test. Call the mbspike ping tool once and print its exact result, then reply DONE.'
      Remove-Item "Env:$v"
    }
    Remove-Item Env:NO_PROXY
  }
  if ($Set -eq 'c4x') {
    # C4: which proxy variable applies to the http:// MCP URL. Each run sets only one variable.
    $pport = FreePort
    $procs += StartPy @((Join-Path $here 'proxy.py'), $pport, (Join-Path $out 'proxy.jsonl'))
    Start-Sleep 1
    foreach ($v in 'HTTPS_PROXY', 'ALL_PROXY') {
      Set-Item "Env:$v" "http://127.0.0.1:$pport"
      $runs += Run-Claude ('c4-' + $v) @{} @{ mcpServers = @{ mbspike = @{ type = 'http'; url = $url; headersHelper = (Helper 'cmd' '' ('cmd' + $v)) } } } 'Harness test. Call the mbspike ping tool once and print its exact result, then reply DONE.'
      Remove-Item "Env:$v"
    }
  }
} finally {
  foreach ($p in $procs) { taskkill /T /F /PID $p.Id 2>$null | Out-Null }
  # The heartbeats end by themselves after 60 seconds; they are not killed by pid, which could have been reused.
}
$cmAfter = ClaudeMemRows
Save @{ runs = $runs; hook_spawn_survived = $hookSpawnSurvived; helper_spawn_survived = $helperSpawnSurvived; claude_mem_before = $cmBefore; claude_mem_after = $cmAfter } 'summary.json' | Out-Null
Write-Host "claude-mem rows before: $cmBefore"
Write-Host "claude-mem rows after:  $cmAfter"
Write-Host "Result folder: $out"
