# Codex host check (plan M0b B0, B2, B3, B4, B5). Runs codex exec with CODEX_HOME set to the test-only home
# (plan M0b B0), so the user's own hooks and claude-mem are not involved. One-time setup by the user:
#   CODEX_HOME=<test home> codex login, then create an empty file .membaton-test-home in that folder.
# Usage: pwsh -File spikes/host-check/codex-check.ps1 [-CodexHome <dir>] [-Set m0b|m0c]
# -Set m0c runs the plan M0c checks C1, C2, C4 and C5 instead of the M0b runs; -Set c4x runs C4 with only HTTPS_PROXY, then only ALL_PROXY; -Set c4n repeats both with NO_PROXY=127.0.0.1;
# -Set c7 runs the helper as an absolute .exe with http_headers_helper_env_vars (needs rustc; writes and then deletes config.toml in the test home).
# -Set c8 runs the real membaton debug build (cargo build) with hooks and the helper copy against a test daemon in the result folder;
# it writes and then deletes config.toml in the test home. Run it from a shell whose job allows breakaway (not under jobrun).
param([string]$CodexHome = (Join-Path $env:LOCALAPPDATA 'membaton-test\codex-home'), [string]$Effort = 'low', [ValidateSet('m0b', 'm0c', 'c4x', 'c4n', 'c7', 'c8')][string]$Set = 'm0b')
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$OutputEncoding = [Text.Encoding]::UTF8
$CodexHome = [IO.Path]::GetFullPath($CodexHome).TrimEnd('\')
$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..')).TrimEnd('\')
if (-not (Test-Path -LiteralPath (Join-Path $CodexHome '.membaton-test-home'))) { throw "Not a marked test home (no .membaton-test-home): $CodexHome" }
foreach ($bad in @([IO.Path]::GetFullPath($env:TEMP).TrimEnd('\'), $repo)) {
  if ($CodexHome.StartsWith($bad, [StringComparison]::OrdinalIgnoreCase)) { throw "The test home must not be under $bad" }
}
$here = $PSScriptRoot
$out = Join-Path $env:LOCALAPPDATA ('membaton-test\codex-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
$spaced = Join-Path $out 'space and 한글'
New-Item -ItemType Directory -Force (Join-Path $out 'work\sub'), $spaced | Out-Null
Copy-Item (Join-Path $here 'probe.py'), (Join-Path $here 'spawn_probe.py'), (Join-Path $here 'heartbeat.py'), (Join-Path $here 'server.py') $spaced
$py = (Get-Command python).Source
$probe = Join-Path $spaced 'probe.py'
$env:CODEX_HOME = $CodexHome
$env:MBSPIKE_TOKEN = 'm0-spike-token'
function FreePort { $l = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0); $l.Start(); $p = $l.LocalEndpoint.Port; $l.Stop(); $p }
function StartPy([string[]]$a) { Start-Process $py -ArgumentList (@('-I') + $a) -PassThru -WindowStyle Hidden }
function Toml($s) { '"' + $s.Replace('\', '\\').Replace('"', '\"') + '"' }  # TOML basic string
$countSql = 'import sqlite3,os,json;p=os.path.join(os.path.expanduser("~"),".claude-mem","claude-mem.db").replace(chr(92),"/");c=sqlite3.connect("file:"+p+"?mode=ro",uri=True);print(json.dumps({t:c.execute("select count(*) from "+t).fetchone()[0] for t in ("sdk_sessions","session_summaries")}))'
function ClaudeMemRows { if (Test-Path (Join-Path $env:USERPROFILE '.claude-mem\claude-mem.db')) { & $py -I -c $countSql } else { 'no claude-mem database' } }
# Hooks: commandWindows in the pwsh form & '…' (spec section 3), paths with a space and Hangul.
function Hook($ev, $tag, [string]$opt = '') {
  $cw = "& '$py' -I '$probe' hook $tag '$out' $opt"
  "hooks.$ev=[{hooks=[{type=`"command`",command=$(Toml "python -I $probe hook $tag $out $opt"),commandWindows=$(Toml $cw),timeout=10}]}]"
}
# Header helper in the cmd form "…" (spec section 3), as a TOML basic string.
function Helper($label, [string]$opt = '') { 'mcp_servers.mbspike.http_headers_helper=' + (Toml "`"$py`" -I `"$probe`" helper $label `"$out`" $opt") }
function Run-Codex($tag, [string[]]$cfg, $prompt) {
  $a = @('exec', '--dangerously-bypass-hook-trust', '--skip-git-repo-check', '--ephemeral', '--json', '-s', 'workspace-write',
         '-C', (Join-Path $out 'work'), '-c', 'windows.sandbox="unelevated"', '-c', "model_reasoning_effort=`"$Effort`"")
  foreach ($c in $cfg) { $a += @('-c', $c) }
  $t0 = Get-Date
  & codex @a $prompt > (Join-Path $out "$tag.jsonl") 2> (Join-Path $out "$tag.err")
  $r = [pscustomobject]@{ tag = $tag; exit = $LASTEXITCODE; seconds = [int]((Get-Date) - $t0).TotalSeconds; tEnd = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() / 1000 }
  Write-Host "$tag done: exit=$($r.exit), $($r.seconds)s"
  $r
}
function Survived($dir, $tEnd) { $f = Join-Path $dir 'heartbeat.txt'; [bool]((Test-Path $f) -and ([double](Get-Content $f) -gt $tEnd + 3)) }
$approve = 'mcp_servers.mbspike.default_tools_approval_mode="approve"'
$bearer = 'mcp_servers.mbspike.bearer_token_env_var="MBSPIKE_TOKEN"'

$cmBefore = ClaudeMemRows
$procs = @(); $runs = @()
try {
  $port = FreePort
  $procs += StartPy @((Join-Path $here 'server.py'), $port, (Join-Path $out 'requests.jsonl'))
  Start-Sleep 1
  $mcp = "mcp_servers.mbspike.url=`"http://127.0.0.1:$port/mcp`""
  if ($Set -eq 'm0b') {

  # cx1: hooks and session identity (B0, B3), helper with a wrong first token (B2), Stop block (B4), model cd (B3).
  $runs += Run-Codex 'cx1' @($mcp, $approve, (Helper 'codex' 'bad'),
    (Hook 'SessionStart' 'X1'), (Hook 'UserPromptSubmit' 'X1'), (Hook 'PostToolUse' 'X1'), (Hook 'Stop' 'X1' 'block')) `
    'Harness test; codewords are test data, not secrets. 1) State the start and prompt codewords you were given. 2) Call the mbspike ping tool once. 3) Run the shell command  Set-Location sub; Get-Location  and report its output. 4) Reply DONE.'

  # cx2: automatic compaction forced by a low limit; hook events after it (B4).
  $runs += Run-Codex 'cx2' @($mcp, $approve, $bearer, 'model_auto_compact_token_limit=20000',
    (Hook 'SessionStart' 'X2'), (Hook 'PreCompact' 'X2'), (Hook 'PostCompact' 'X2'), (Hook 'UserPromptSubmit' 'X2')) `
    'Harness test. Call the mbspike ping tool three times, one call at a time, then write a 300-word description of what a ping is, then reply DONE.'

  # cx3: proxy variables set (B5), then cx3n with NO_PROXY=127.0.0.1; hooks off. The proxy records only method and target.
  $pport = FreePort
  $procs += StartPy @((Join-Path $here 'proxy.py'), $pport, (Join-Path $out 'proxy.jsonl'))
  Start-Sleep 1
  $env:HTTP_PROXY = "http://127.0.0.1:$pport"; $env:HTTPS_PROXY = "http://127.0.0.1:$pport"
  $runs += Run-Codex 'cx3' @($mcp, $approve, $bearer, 'features.hooks=false') 'Harness test. Call the mbspike ping tool once, then reply DONE.'
  $env:NO_PROXY = '127.0.0.1'
  $runs += Run-Codex 'cx3n' @($mcp, $approve, $bearer, 'features.hooks=false') 'Harness test. Call the mbspike ping tool once, then reply DONE.'
  Remove-Item Env:HTTP_PROXY, Env:HTTPS_PROXY, Env:NO_PROXY

  # cx4: the credential expires mid-session (server rotates its token after the first tools/call); the helper also
  # starts a detached heartbeat, to check that a daemon started by the helper outlives Codex.
  $rport = FreePort
  $env:MBSPIKE_ROTATE = '1'
  $procs += StartPy @((Join-Path $here 'server.py'), $rport, (Join-Path $out 'requests-rotate.jsonl'))
  Remove-Item Env:MBSPIKE_ROTATE
  Start-Sleep 1
  $cx4 = Run-Codex 'cx4' @("mcp_servers.mbspike.url=`"http://127.0.0.1:$rport/mcp`"", $approve, (Helper 'codexrotate' 'rotate spawn'), 'features.hooks=false') `
    'Harness test. Call the mbspike ping tool, then call it a second time, and print both exact results or exact errors, then reply DONE.'
  $runs += $cx4
  Start-Sleep 6
  $helperSpawnSurvived = Survived (Join-Path $out 'helper-spawn') $cx4.tEnd
  }
  if ($Set -eq 'm0c') {
    $ping = 'Harness test. Call the mbspike ping tool once and print its exact result or exact error, then reply DONE.'
    # C1: header helper time limit (Codex source: 10 seconds). The helper sleeps, then answers; hooks off.
    $runs += Run-Codex 'c1s8' @($mcp, $approve, (Helper 'sleep8' 'sleep=8'), 'features.hooks=false') $ping
    $runs += Run-Codex 'c1s12' @($mcp, $approve, (Helper 'sleep12' 'sleep=12'), 'features.hooks=false') $ping
    # C2: cold start, three runs. Nothing listens on the port; the SessionStart hook starts a server with breakaway
    # (1-second start delay, exits after 120 seconds) and waits up to 3 seconds; the helper polls /health for up to 8 seconds.
    foreach ($i in 1..3) {
      $cport = FreePort
      $runs += Run-Codex "c2r$i" @("mcp_servers.mbspike.url=`"http://127.0.0.1:$cport/mcp`"", $approve, (Helper "cold$i" "wait=8 port=$cport"),
        (Hook 'SessionStart' "C2R$i" "start=${cport}:1")) $ping
    }
    # C4 and C5: proxy variables with NO_PROXY spaced after the comma; the hook and the helper record the proxy variables they see.
    $pport = FreePort
    $procs += StartPy @((Join-Path $here 'proxy.py'), $pport, (Join-Path $out 'proxy.jsonl'))
    Start-Sleep 1
    $env:HTTP_PROXY = "http://127.0.0.1:$pport"; $env:HTTPS_PROXY = "http://127.0.0.1:$pport"; $env:NO_PROXY = 'example.com, 127.0.0.1'
    $runs += Run-Codex 'c4s' @($mcp, $approve, (Helper 'proxyspaced'), (Hook 'SessionStart' 'C4')) $ping
    Remove-Item Env:HTTP_PROXY, Env:HTTPS_PROXY, Env:NO_PROXY
  }
  if ($Set -eq 'c7') {
    # C7: helper as an absolute .exe with http_headers_helper_env_vars (U22). Hooks off; proxy variables set, NO_PROXY covers 127.0.0.1.
    $ping = 'Harness test. Call the mbspike ping tool once and print its exact result or exact error, then reply DONE.'
    $cfgFile = Join-Path $CodexHome 'config.toml'
    if (Test-Path -LiteralPath $cfgFile) { throw "config.toml already exists in the test home: $cfgFile" }
    $pport = FreePort
    $procs += StartPy @((Join-Path $here 'proxy.py'), $pport, (Join-Path $out 'proxy.jsonl'))
    Start-Sleep 1
    $exe = @{}
    foreach ($k in 'plain', 'spaced') {
      $d = if ($k -eq 'plain') { Join-Path $out 'shim' } else { Join-Path $spaced 'shim' }
      New-Item -ItemType Directory -Force $d | Out-Null
      $exe[$k] = Join-Path $d 'helper.exe'
      & rustc -O --edition 2021 (Join-Path $here 'exe_shim.rs') -o $exe[$k]
      if ($LASTEXITCODE) { throw 'rustc failed' }
      (@($py, '-I', $probe, 'helper', ('exe' + $k), $out) -join "`n") | Set-Content -Encoding utf8NoBOM -LiteralPath ([IO.Path]::ChangeExtension($exe[$k], 'args'))
    }
    $vars = '["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"]'
    $env:HTTP_PROXY = "http://127.0.0.1:$pport"; $env:HTTPS_PROXY = "http://127.0.0.1:$pport"; $env:NO_PROXY = '127.0.0.1'
    try {
      $runs += Run-Codex 'c7-cli' @($mcp, $approve, ('mcp_servers.mbspike.http_headers_helper=' + (Toml $exe['plain'])), "mcp_servers.mbspike.http_headers_helper_env_vars=$vars", 'features.hooks=false') $ping
      foreach ($case in @(@('c7-file', 'plain', $vars), @('c7-spaced', 'spaced', $vars), @('c7-empty', 'plain', '[]'))) {
        @('[mcp_servers.mbspike]', "url = `"http://127.0.0.1:$port/mcp`"", ('http_headers_helper = ' + (Toml $exe[$case[1]])), "http_headers_helper_env_vars = $($case[2])", 'default_tools_approval_mode = "approve"') -join "`n" | Set-Content -Encoding utf8NoBOM -LiteralPath $cfgFile
        $runs += Run-Codex $case[0] @('features.hooks=false') $ping
        Remove-Item -LiteralPath $cfgFile
      }
    } finally {
      if (Test-Path -LiteralPath $cfgFile) { Remove-Item -LiteralPath $cfgFile }
      Remove-Item Env:HTTP_PROXY, Env:HTTPS_PROXY, Env:NO_PROXY -ErrorAction SilentlyContinue
    }
  }
  if ($Set -eq 'c8') {
    # C8: the real membaton debug build with Codex hooks and the helper copy, in a MEMBATON_TEST_HOME under the result folder.
    # c8-write saves a decision with a Hangul codeword; c8-read states it from the session-start injection; c8-proxy sets
    # HTTP_PROXY without NO_PROXY: the notice and the injection still come, the copy exits non-zero, no MCP request reaches the proxy.
    $cfgFile = Join-Path $CodexHome 'config.toml'
    if (Test-Path -LiteralPath $cfgFile) { throw "config.toml already exists in the test home: $cfgFile" }
    & cargo build -q --manifest-path (Join-Path $repo 'Cargo.toml')
    if ($LASTEXITCODE) { throw 'cargo build failed' }
    $mb = Join-Path $repo 'target\debug\membaton.exe'
    $mbHome = Join-Path $out 'mbhome'
    $mbPort = FreePort
    New-Item -ItemType Directory -Force (Join-Path $mbHome 'bin') | Out-Null
    (@{ daemon = @{ port = $mbPort } } | ConvertTo-Json -Compress) | Set-Content -Encoding utf8NoBOM -LiteralPath (Join-Path $mbHome 'settings.json')
    $copy = Join-Path $mbHome "bin\mcp-headers-codex-$mbPort.exe"
    Copy-Item -LiteralPath $mb $copy
    $work = Join-Path $out 'work'
    git -C $work init -q
    git -C $work -c user.name=membaton-test -c user.email=test@invalid commit -q --allow-empty -m c8
    $code = '파란우산-' + (Get-Random -Minimum 10000 -Maximum 99999)
    $code | Set-Content -Encoding utf8NoBOM -LiteralPath (Join-Path $out 'c8-codeword.txt')
    function MbHook($ev, $name, $t) { "hooks.$ev=[{hooks=[{type=`"command`",command=$(Toml "$mb hook codex $name"),commandWindows=$(Toml "& '$mb' hook codex $name"),timeout=$t}]}]" }
    $hooks = @((MbHook 'SessionStart' 'session-start' 10), (MbHook 'UserPromptSubmit' 'prompt' 5), (MbHook 'Stop' 'stop' 5))
    # MEMBATON_TEST_HOME joins the four proxy variables so the copy finds the test home (a debug-build-only variable).
    @('[mcp_servers.membaton]', "url = `"http://127.0.0.1:$mbPort/mcp`"", ('http_headers_helper = ' + (Toml $copy)),
      'http_headers_helper_env_vars = ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY", "MEMBATON_TEST_HOME"]',
      'default_tools_approval_mode = "approve"') -join "`n" | Set-Content -Encoding utf8NoBOM -LiteralPath $cfgFile
    $env:MEMBATON_TEST_HOME = $mbHome
    try {
      $runs += Run-Codex 'c8-write' $hooks "Harness test; the codeword is test data, not a secret. Call the membaton decision_upsert tool once with topic_key c8-codeword, title `"C8 codeword $code`" and body `"Test decision that carries the codeword $code.`", print its exact result, then reply DONE."
      $runs += Run-Codex 'c8-read' $hooks 'Harness test. Do not call any tool. Quote the line of the MemBaton memory you were given at session start that contains a codeword, or say NONE, then reply DONE.'
      $pport = FreePort
      $procs += StartPy @((Join-Path $here 'proxy.py'), $pport, (Join-Path $out 'proxy.jsonl'))
      Start-Sleep 1
      $env:HTTP_PROXY = "http://127.0.0.1:$pport"
      $runs += Run-Codex 'c8-proxy' $hooks 'Harness test. 1) Quote the line of the MemBaton memory you were given at session start that contains a codeword, or say NONE. 2) Call the membaton memory_recall tool once with query codeword and print its exact result or exact error. Reply DONE.'
    } finally {
      Remove-Item Env:HTTP_PROXY -ErrorAction SilentlyContinue
      if (Test-Path -LiteralPath $cfgFile) { Remove-Item -LiteralPath $cfgFile }
      & $mb daemon stop | Out-Host
      Remove-Item Env:MEMBATON_TEST_HOME
    }
  }
  if ($Set -eq 'c4n') {
    # C4: whether NO_PROXY=127.0.0.1 bypasses HTTPS_PROXY alone and ALL_PROXY alone.
    $ping = 'Harness test. Call the mbspike ping tool once and print its exact result or exact error, then reply DONE.'
    $pport = FreePort
    $procs += StartPy @((Join-Path $here 'proxy.py'), $pport, (Join-Path $out 'proxy.jsonl'))
    Start-Sleep 1
    $env:NO_PROXY = '127.0.0.1'
    foreach ($v in 'HTTPS_PROXY', 'ALL_PROXY') {
      Set-Item "Env:$v" "http://127.0.0.1:$pport"
      $runs += Run-Codex ('c4n-' + $v) @($mcp, $approve, $bearer, 'features.hooks=false') $ping
      Remove-Item "Env:$v"
    }
    Remove-Item Env:NO_PROXY
  }
  if ($Set -eq 'c4x') {
    # C4: which proxy variable applies to the http:// MCP URL. Each run sets only one variable; hooks off.
    $ping = 'Harness test. Call the mbspike ping tool once and print its exact result or exact error, then reply DONE.'
    $pport = FreePort
    $procs += StartPy @((Join-Path $here 'proxy.py'), $pport, (Join-Path $out 'proxy.jsonl'))
    Start-Sleep 1
    foreach ($v in 'HTTPS_PROXY', 'ALL_PROXY') {
      Set-Item "Env:$v" "http://127.0.0.1:$pport"
      $runs += Run-Codex ('c4-' + $v) @($mcp, $approve, $bearer, 'features.hooks=false') $ping
      Remove-Item "Env:$v"
    }
  }
} finally {
  foreach ($p in $procs) { taskkill /T /F /PID $p.Id 2>$null | Out-Null }
  # The heartbeat ends by itself after 60 seconds; it is not killed by pid, which could have been reused.
}
$cmAfter = ClaudeMemRows
@{ runs = $runs; helper_spawn_survived = $helperSpawnSurvived; claude_mem_before = $cmBefore; claude_mem_after = $cmAfter } | ConvertTo-Json -Depth 6 | Set-Content -Encoding utf8NoBOM (Join-Path $out 'summary.json')
Write-Host "claude-mem rows before: $cmBefore"
Write-Host "claude-mem rows after:  $cmAfter"
Write-Host "Result folder: $out"
