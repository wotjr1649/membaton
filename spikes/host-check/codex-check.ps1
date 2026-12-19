# Codex host check (plan M0b B0, B2, B3, B4, B5). Runs codex exec with CODEX_HOME set to the test-only home
# (plan M0b B0), so the user's own hooks are not involved. The run fails when a config layer (CODEX_HOME, the work folder) defines a hook
# (summary.json). One-time setup by the user:
#   CODEX_HOME=<test home> codex login, then create an empty file .membaton-test-home in that folder.
# Usage: pwsh -File spikes/host-check/codex-check.ps1 [-CodexHome <dir>] [-Set m0b|m0c]
# -Set m0c runs the plan M0c checks C1, C2, C4 and C5 instead of the M0b runs; -Set c4x runs C4 with only HTTPS_PROXY, then only ALL_PROXY; -Set c4n repeats both with NO_PROXY=127.0.0.1;
# -Set c7 runs the helper as an absolute .exe with http_headers_helper_env_vars (needs rustc; writes and then deletes config.toml in the test home).
# -Set c8 runs the real membaton debug build (cargo build) with hooks and a test copy of plugin/codex (MCP relay) installed from a
# local marketplace, against a test daemon; config.toml in the test home must be absent and ends so. Run it from a shell whose job
# allows breakaway (not under jobrun).
# -Set h11 runs the 0011 H11 synthetic acceptance (persisted sessions, a summarizer stub, forget and restore) against a test
# daemon started directly; also from a shell whose job allows breakaway. Writes h11.json (ids, states and counts only).
# -Set p8 runs the 0012 P8 synthetic acceptance: v0.5.3's h11 in a worktree for a schema 4 home, then the current build on it
# (migration, RC3, RC5, retire, two-step forget on the CLI and over MCP); also breakaway. Writes p8.json (ids, states, counts).
# -Set cold runs the 0003 D8 Codex cold start (U17): three runs of an optimized build with a new test home each, no daemon
# before the first turn; also from a shell whose job allows breakaway.
# -Set d0 [-Part all|cli|h5|h3|h1|h4|h6] runs the 0003 D0 host checks (see that block); -Part h6 is interactive (the Codex TUI).
param([string]$CodexHome = (Join-Path $env:LOCALAPPDATA 'membaton-test\codex-home'), [string]$Effort = 'low', [string]$Model = 'gpt-6-luna', [ValidateSet('m0b', 'm0c', 'c4x', 'c4n', 'c7', 'c8', 'h11', 'p8', 'cold', 'd0')][string]$Set = 'm0b',
      [ValidateSet('all', 'cli', 'h5', 'h3', 'h1', 'h1cfg', 'h4', 'h6')][string]$Part = 'all')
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
if ($Set -eq 'c8' -and (Test-Path -LiteralPath $out)) { throw 'c8 requires a new run folder' }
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
# Codex's JSON stream does not report hooks, so the proof is structural: a run reads hooks from its config layers only (CODEX_HOME and the
# work folder), and neither may define one; the run's own hooks are -c flags. Any hooks.json or [hooks] table there fails the run.
function LoadedHooks {
  $layers = foreach ($d in $CodexHome, (Join-Path $out 'work\.codex')) { Join-Path $d 'hooks.json'; Join-Path $d 'config.toml' }
  $foreign = @($layers | Where-Object { (Test-Path -LiteralPath $_) -and ($_ -like '*hooks.json' -or (Select-String -LiteralPath $_ -Pattern '^\s*(\[+hooks\b|hooks\s*[.=])' -Quiet)) })
  [pscustomobject]@{ foreign = $foreign }
}
# Hooks: commandWindows in the pwsh form & '…' (spec section 3), paths with a space and Hangul.
function Hook($ev, $tag, [string]$opt = '') {
  $cw = "& '$py' -I '$probe' hook $tag '$out' $opt"
  "hooks.$ev=[{hooks=[{type=`"command`",command=$(Toml "python -I $probe hook $tag $out $opt"),commandWindows=$(Toml $cw),timeout=10}]}]"
}
# Header helper in the cmd form "…" (spec section 3), as a TOML basic string.
function Helper($label, [string]$opt = '') { 'mcp_servers.mbspike.http_headers_helper=' + (Toml "`"$py`" -I `"$probe`" helper $label `"$out`" $opt") }
function Run-Codex($tag, [string[]]$cfg, $prompt) {
  $a = @('exec', '--dangerously-bypass-hook-trust', '--skip-git-repo-check', '--ephemeral', '--json', '-s', 'workspace-write',
         '-C', (Join-Path $out 'work'), '-c', 'windows.sandbox="unelevated"', '-c', "model_reasoning_effort=`"$Effort`"", '-c', "model=`"$Model`"")
  foreach ($c in $cfg) { $a += @('-c', $c) }
  $t0 = Get-Date
  & codex @a $prompt > (Join-Path $out "$tag.jsonl") 2> (Join-Path $out "$tag.err")
  $r = [pscustomobject]@{ tag = $tag; exit = $LASTEXITCODE; seconds = [int]((Get-Date) - $t0).TotalSeconds; tEnd = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() / 1000 }
  Write-Host "$tag done: exit=$($r.exit), $($r.seconds)s"
  if ($Set -eq 'c8' -and $r.exit) { throw "$tag failed" }
  $r
}
function Survived($dir, $tEnd) { $f = Join-Path $dir 'heartbeat.txt'; [bool]((Test-Path $f) -and ([double](Get-Content $f) -gt $tEnd + 3)) }
$approve = 'mcp_servers.mbspike.default_tools_approval_mode="approve"'
$bearer = 'mcp_servers.mbspike.bearer_token_env_var="MBSPIKE_TOKEN"'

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
    # C8: the real membaton debug build through a test copy of plugin/codex installed from a local marketplace in the test
    # home: its MCP relay entry with the debug-only --home <test home> added to the relay line (0003 spec section 4). Codex
    # gives MCP servers only fixed variables (LOCALAPPDATA among them), so the relay is the exe under a test LOCALAPPDATA with
    # a space and Hangul (the real %LOCALAPPDATA%\membaton is never used). The hooks stay config hooks (-c hooks.*): plugin
    # hooks give no context under --dangerously-bypass-hook-trust, so the copy has none. c8-write saves a decision with a
    # Hangul codeword; c8-read states it from the session-start injection; c8-proxy sets HTTP_PROXY without NO_PROXY: no
    # notice (U56), the injection still comes and the call works. config.toml in the test home must be absent; it ends so.
    $cfgFile = Join-Path $CodexHome 'config.toml'
    if (Test-Path -LiteralPath $cfgFile) { throw "config.toml already exists in the test home: $cfgFile" }
    $cache = Join-Path $CodexHome 'plugins\cache\mbtest'
    if ((Test-Path -LiteralPath $cache) -or (LoadedHooks).foreign.Count) { throw 'c8 requires a clean test plugin and hook configuration' }
    foreach ($dir in $CodexHome, (Join-Path $CodexHome 'plugins'), (Split-Path -Parent $cache)) {
      if ((Test-Path -LiteralPath $dir) -and (Get-Item -Force -LiteralPath $dir).LinkType) { throw 'c8 requires an unlinked plugin cache path' }
    }
    & cargo build -q --manifest-path (Join-Path $repo 'Cargo.toml')
    if ($LASTEXITCODE) { throw 'cargo build failed' }
    $mb = Join-Path $repo 'target\debug\membaton.exe'
    $mbHome = Join-Path $out 'mbhome'
    $mbPort = FreePort
    # unquoted in the relay line: a host may pass quotes inside cmd's /c argument as \"
    if ($mbHome -match '\s') { throw "the test home path must have no space: $mbHome" }
    New-Item -ItemType Directory -Force $mbHome | Out-Null
    (@{ daemon = @{ port = $mbPort }; summarizer = @{ backends = @('anthropic'); daily_calls = 0 } } | ConvertTo-Json -Depth 4 -Compress) | Set-Content -Encoding utf8NoBOM -LiteralPath (Join-Path $mbHome 'settings.json')
    $la = Join-Path $out 'la space 한글'
    New-Item -ItemType Directory -Force (Join-Path $la 'membaton\bin') | Out-Null
    Copy-Item -LiteralPath $mb (Join-Path $la 'membaton\bin\membaton.exe')
    $mkt = Join-Path $out 'market'
    $plug = Join-Path $mkt 'plugins\membaton'
    New-Item -ItemType Directory -Force (Join-Path $mkt '.agents\plugins') | Out-Null
    New-Item -ItemType Directory -Force $plug | Out-Null
    Get-ChildItem -Force -LiteralPath (Join-Path $repo 'plugin\codex') | Where-Object Name -NE 'hooks' | Copy-Item -Recurse -Destination $plug
    $entry = Get-Content -Raw -LiteralPath (Join-Path $plug '.mcp.json') | ConvertFrom-Json -AsHashtable
    $entry.mcpServers.membaton.args[3] += " --home $mbHome"
    $entry | ConvertTo-Json -Depth 8 | Set-Content -Encoding utf8NoBOM -LiteralPath (Join-Path $plug '.mcp.json')
    @{ name = 'mbtest'; interface = @{ displayName = 'MemBaton test' }; plugins = @(@{ name = 'membaton'; source = @{ source = 'local'; path = './plugins/membaton' }; policy = @{ installation = 'AVAILABLE'; authentication = 'ON_INSTALL' }; category = 'Developer Tools' }) } |
      ConvertTo-Json -Depth 8 | Set-Content -Encoding utf8NoBOM -LiteralPath (Join-Path $mkt '.agents\plugins\marketplace.json')
    $work = Join-Path $out 'work'
    git -C $work init -q
    git -C $work -c user.name=membaton-test -c user.email=test@invalid commit -q --allow-empty -m c8
    $code = '파란우산-' + (Get-Random -Minimum 10000 -Maximum 99999)
    $code | Set-Content -Encoding utf8NoBOM -LiteralPath (Join-Path $out 'c8-codeword.txt')
    function MbHook($ev, $name, $t) { "hooks.$ev=[{hooks=[{type=`"command`",command=$(Toml "$mb hook codex $name"),commandWindows=$(Toml "& '$mb' hook codex $name"),timeout=$t}]}]" }
    $hooks = @((MbHook 'SessionStart' 'session-start' 10), (MbHook 'UserPromptSubmit' 'prompt' 5), (MbHook 'Stop' 'stop' 5))
    $env:MEMBATON_TEST_HOME = $mbHome
    try {
      & codex plugin marketplace add $mkt 2>&1 | Out-File -Encoding utf8 (Join-Path $out 'c8-install.txt')
      if ($LASTEXITCODE) { throw 'codex marketplace add failed' }
      & codex plugin add membaton@mbtest 2>&1 | Out-File -Append -Encoding utf8 (Join-Path $out 'c8-install.txt')
      if ($LASTEXITCODE) { throw 'codex plugin add failed; see c8-install.txt' }
      $savedLa = $env:LOCALAPPDATA; $env:LOCALAPPDATA = $la
      try {
        $runs += Run-Codex 'c8-write' $hooks "Harness test; the codeword is test data, not a secret. Call the membaton decision_upsert tool once with topic_key c8-codeword, title `"C8 codeword $code`" and body `"Test decision that carries the codeword $code.`", print its exact result, then reply DONE."
        $readPrompt = 'Harness test. Do not call any tool. Quote the line of the MemBaton memory you were given at session start that contains a codeword, or say NONE, then reply DONE.'
        $runs += Run-Codex 'c8-read' $hooks $readPrompt
        $pport = FreePort
        $procs += StartPy @((Join-Path $here 'proxy.py'), $pport, (Join-Path $out 'proxy.jsonl'))
        Start-Sleep 1
        $env:HTTP_PROXY = "http://127.0.0.1:$pport"
        $runs += Run-Codex 'c8-proxy' $hooks 'Harness test. 1) Quote the line of the MemBaton memory you were given at session start that contains a codeword, or say NONE. 2) Call the membaton memory_recall tool once with query codeword and print its exact result or exact error. Reply DONE.'
        & $py -I (Join-Path $here 'c8_turns.py') codex $readPrompt
        if ($LASTEXITCODE) { throw 'c8 turn check failed' }
      } finally { $env:LOCALAPPDATA = $savedLa }
    } finally {
      Remove-Item Env:HTTP_PROXY -ErrorAction SilentlyContinue
      & codex plugin remove membaton@mbtest 2>&1 | Out-File -Append -Encoding utf8 (Join-Path $out 'c8-install.txt')
      & codex plugin marketplace remove mbtest 2>&1 | Out-File -Append -Encoding utf8 (Join-Path $out 'c8-install.txt')
      if (Test-Path -LiteralPath $cfgFile) { Remove-Item -LiteralPath $cfgFile }
      & $mb daemon stop | Out-Host
      Remove-Item Env:MEMBATON_TEST_HOME
      if (Test-Path -LiteralPath $cache) {
        $resolved = (Resolve-Path -LiteralPath $cache).ProviderPath
        if ($resolved -ne $cache -or (Get-Item -Force -LiteralPath $cache).LinkType) { throw 'unexpected c8 cache location' }
        Remove-Item -Recurse -Force -LiteralPath $resolved
      }
    }
  }
  if ($Set -eq 'h11') {
    # 0011 H11: synthetic acceptance against a test daemon (debug build). The summarizer is the anthropic backend
    # pointed at a local stub (sumstub.py) through the debug-only MEMBATON_TEST_SUMMARIZER_URL. ensure gives the daemon
    # a minimal environment without that variable, so this set starts the daemon directly (daemon run --home) and the
    # hooks find it running; the plugin (MCP relay) is not needed. Routing as c8: config hooks (MbHook) and
    # MEMBATON_TEST_HOME. Sessions persist (no --ephemeral): session 1, then session 2 once session 1's summary is
    # written, then session 2 resumed; then forget and restore. h11.json records ids, states and counts only.
    $cfgFile = Join-Path $CodexHome 'config.toml'
    if (Test-Path -LiteralPath $cfgFile) { throw "config.toml already exists in the test home: $cfgFile" }
    & cargo build -q --manifest-path (Join-Path $repo 'Cargo.toml')
    if ($LASTEXITCODE) { throw 'cargo build failed' }
    $tgt = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $repo 'target' }
    $mb = Join-Path $tgt 'debug\membaton.exe'
    $mbHome = Join-Path $out 'mbhome'
    if ($mbHome -match '\s') { throw "the test home path must have no space: $mbHome" }
    New-Item -ItemType Directory -Force $mbHome | Out-Null
    $sport = FreePort
    @{ daemon = @{ port = (FreePort) }; summarizer = @{ backends = @('anthropic'); idle_minutes = 1 } } | ConvertTo-Json -Depth 4 -Compress |
      Set-Content -Encoding utf8NoBOM -LiteralPath (Join-Path $mbHome 'settings.json')
    'ANTHROPIC_API_KEY=h11-stub-placeholder' | Set-Content -Encoding utf8NoBOM -LiteralPath (Join-Path $mbHome '.env')  # not a key: the stub ignores it
    $procs += StartPy @((Join-Path $here 'sumstub.py'), $sport, (Join-Path $out 'stub.jsonl'))
    $work = Join-Path $out 'work'
    'h11' | Set-Content -Encoding utf8NoBOM -LiteralPath (Join-Path $work 'notes.txt')
    git -C $work init -q
    git -C $work add notes.txt
    git -C $work -c user.name=membaton-test -c user.email=test@invalid commit -q -m h11
    function MbHook($ev, $name, $t) { "hooks.$ev=[{hooks=[{type=`"command`",command=$(Toml "$mb hook codex $name"),commandWindows=$(Toml "& '$mb' hook codex $name"),timeout=$t}]}]" }
    $hooks = @((MbHook 'SessionStart' 'session-start' 10), (MbHook 'UserPromptSubmit' 'prompt' 5), (MbHook 'Stop' 'stop' 5))
    $db = Join-Path $mbHome 'membaton.db'
    function Q { & $py -I (Join-Path $here 'h11_query.py') $db | ConvertFrom-Json }
    # Waits until the session has n written summaries (8 minutes at most); returns the last query.
    function WaitWritten($sid, $n) {
      $until = (Get-Date).AddMinutes(8)
      do { Start-Sleep 10; $q = Q } while (@($q.summary_log | Where-Object { $_.session_id -eq $sid -and $_.outcome -eq 'written' }).Count -lt $n -and (Get-Date) -lt $until)
      $q
    }
    function LastCp($q, $sid) { ($q.memory | Where-Object { $_.kind -eq 'checkpoint' -and $_.session_id -eq $sid } | Sort-Object seq | Select-Object -Last 1).id }  # not Cp: an alias of Copy-Item
    function RunH11($tag, [string[]]$head, $prompt) {
      $a = $head + @('--dangerously-bypass-hook-trust', '--skip-git-repo-check', '--json', '-c', 'sandbox_mode="workspace-write"', '-c', 'windows.sandbox="unelevated"',
        '-c', "model_reasoning_effort=`"$Effort`"", '-c', "model=`"$Model`"")
      foreach ($c in $hooks) { $a += @('-c', $c) }
      $t0 = Get-Date
      Push-Location $work
      try { & codex @a $prompt > (Join-Path $out "$tag.jsonl") 2> (Join-Path $out "$tag.err") } finally { Pop-Location }
      $tid = (Get-Content -LiteralPath (Join-Path $out "$tag.jsonl") | ForEach-Object { try { $_ | ConvertFrom-Json } catch {} } | Where-Object { $_.type -eq 'thread.started' } | Select-Object -First 1).thread_id
      $r = [pscustomobject]@{ tag = $tag; exit = $LASTEXITCODE; seconds = [int]((Get-Date) - $t0).TotalSeconds; thread = $tid }
      Write-Host "$tag done: exit=$($r.exit), $($r.seconds)s, thread $tid"
      $r
    }
    $sessionsBefore = @(Get-ChildItem -LiteralPath (Join-Path $CodexHome 'sessions') -Recurse -File -ErrorAction SilentlyContinue | ForEach-Object FullName)
    $h = [ordered]@{}
    $env:MEMBATON_TEST_HOME = $mbHome
    # daemon run needs the token file, which only ensure creates: one ensure start, stopped at once (counted in state\starts).
    & $mb ensure | Out-Null
    & $mb daemon stop | Out-Null
    $startsFile = Join-Path $mbHome 'state\starts'
    $h.ensure_starts_before = if (Test-Path -LiteralPath $startsFile) { @(Get-Content -LiteralPath $startsFile).Count } else { 0 }
    $env:MEMBATON_TEST_SUMMARIZER_URL = "http://127.0.0.1:$sport"
    $daemon = Start-Process $mb -ArgumentList @('daemon', 'run', '--home', $mbHome) -PassThru -WindowStyle Hidden
    Remove-Item Env:MEMBATON_TEST_SUMMARIZER_URL
    try {
      $until = (Get-Date).AddSeconds(20)
      do { Start-Sleep 1; $st = (& $mb daemon status 2>&1 | Out-String).Trim() } while ($st -notmatch "pid=$($daemon.Id)\b" -and (Get-Date) -lt $until)
      $h.daemon_pid = $daemon.Id
      $h.daemon_status_at_start_has_pid = $st -match "pid=$($daemon.Id)\b"
      & $mb summarizer test *> (Join-Path $out 'h11-sumtest.txt')
      $h.summarizer_test_exit = $LASTEXITCODE
      if ($LASTEXITCODE) { throw 'membaton summarizer test failed; see h11-sumtest.txt' }
      # 3. Session 1: one edit turn, then its summary written.
      $s1 = RunH11 'h11-s1' @('exec') 'Harness test. Append the line "step one" to notes.txt in the current folder, then reply DONE.'
      $q = WaitWritten $s1.thread 1
      $A = LastCp $q $s1.thread
      $h.s1 = [ordered]@{ thread = $s1.thread; exit = $s1.exit; checkpoint = $A; written = @($q.summary_log | Where-Object { $_.session_id -eq $s1.thread -and $_.outcome -eq 'written' }).Count }
      if (-not $A) { throw 'session 1 has no written checkpoint' }
      # 4. Session 2 starts from session 1's handoff.
      $s2 = RunH11 'h11-s2' @('exec') 'Harness test. Append the line "step two" to notes.txt in the current folder, then reply DONE.'
      $q = WaitWritten $s2.thread 1
      $B = LastCp $q $s2.thread
      $h.s2 = [ordered]@{ thread = $s2.thread; exit = $s2.exit; checkpoint = $B
        start_rows = @($q.delivery | Where-Object { $_.session_id -eq $s2.thread -and $_.kind -eq 'start' } | Select-Object source, attempt, state, memory_id)
        sources = @($q.sources | Where-Object { $_.memory_id -eq $B } | ForEach-Object source_id) }
      $h.s2.start_delivered_with_A = [bool]($h.s2.start_rows | Where-Object { $_.state -eq 'delivered' -and $_.memory_id -eq $A })
      $h.s2.source_is_A = ($h.s2.sources -join ',') -eq "$A"
      if ($B) {
        Push-Location $work  # the memory commands take the project from the current folder
        try { $show = (& $mb show $B 2>&1 | Out-String) -split "\r?\n" } finally { Pop-Location }
        $titleA = (& $py -I (Join-Path $here 'h11_query.py') $db title $A | Out-String).Trim()
        $i = [array]::IndexOf($show, 'Sources:')
        $h.s2.show_lists_A_title = ($i -ge 0) -and ($show[$i + 1] -eq "- $titleA")
      }
      # 5. Session 2 resumed: its new summary supersedes the previous one.
      $s3 = RunH11 'h11-s2r' @('exec', 'resume', $s2.thread) 'Harness test. Append the line "step three" to notes.txt in the current folder, then reply DONE.'
      $q = WaitWritten $s2.thread 2
      $C = LastCp $q $s2.thread
      $state = { param($q, $id) ($q.memory | Where-Object id -eq $id) }
      $h.s2r = [ordered]@{ thread = $s3.thread; exit = $s3.exit; checkpoint = $C; B_state = (& $state $q $B).state; C_state = (& $state $q $C).state
        sources = @($q.sources | Where-Object { $_.memory_id -eq $C } | ForEach-Object source_id)
        start_rows = @($q.delivery | Where-Object { $_.session_id -eq $s2.thread -and $_.kind -eq 'start' }).Count }
      $h.s2r.sources_include_B = $h.s2r.sources -contains $B  # with the earlier ancestors (the closure), A among them
      # 6. Forget A (cascade), then restore its root.
      Push-Location $work
      try {
        $fo = (& $mb forget $A 2>&1 | Out-String) -split "\r?\n"
        $h.forget_exit = $LASTEXITCODE
        $q = Q
        $h.after_forget = @($A, $B, $C | ForEach-Object { $m = & $state $q $_; [ordered]@{ id = $_; state = $m.state; forgotten_from = $m.forgotten_from; root = $m.forget_root_id } })
        $h.forget_output = [ordered]@{
          forgot = ($fo | Where-Object { $_ -like 'forgot:*' }) -replace '^forgot: ', ''
          cascade_ids = @($fo | ForEach-Object { if ($_ -match '^cascade: (\d+) ') { [int]$Matches[1] } })
          cascade_superseded = ($fo | Where-Object { $_ -like 'cascade (superseded):*' }) -replace '^cascade \(superseded\): ', ''
          guidance_line = [bool]($fo | Where-Object { $_ -like 'These later checkpoints may also hold later work.*' }) }
        $root = (& $state $q $A).forget_root_id
        $ro = (& $mb restore $root 2>&1 | Out-String).Trim()
        $h.restore_exit = $LASTEXITCODE
        $h.restore_output = $ro -replace '^restored: ', ''
        $q = Q
        $h.after_restore = @($A, $B, $C | ForEach-Object { $m = & $state $q $_; [ordered]@{ id = $_; state = $m.state; forgotten_from = $m.forgotten_from; root = $m.forget_root_id } })
      } finally { Pop-Location }
      # 7. Latency of the served blocks and the daemon's start.
      $lat = @($q.metrics | Where-Object { $null -ne $_.latency_ms } | ForEach-Object { [int]$_.latency_ms } | Sort-Object)
      $h.metrics = [ordered]@{ rows = $lat.Count; p90_ms = if ($lat.Count) { $lat[[math]::Ceiling(0.9 * $lat.Count) - 1] } else { $null }; max_ms = if ($lat.Count) { $lat[-1] } else { $null }
        points = @($q.metrics | Group-Object point | ForEach-Object { "$($_.Name)=$($_.Count)" }) }
      $log = Join-Path $mbHome 'logs\hook.log'
      $h.hook_log_lines = if (Test-Path -LiteralPath $log) { @(Get-Content -LiteralPath $log).Count } else { 0 }
      $h.hook_log_kinds = if (Test-Path -LiteralPath $log) { @(Get-Content -LiteralPath $log | ForEach-Object { ($_ -split ' ', 4)[1..2] -join ' ' } | Group-Object | ForEach-Object { "$($_.Name)=$($_.Count)" }) } else { @() }
      $h.ensure_starts_after = if (Test-Path -LiteralPath $startsFile) { @(Get-Content -LiteralPath $startsFile).Count } else { 0 }
      $h.daemon_alive_at_end = -not $daemon.HasExited
      $h.daemon_status_at_end_has_pid = (& $mb daemon status 2>&1 | Out-String) -match "pid=$($daemon.Id)\b"
      $h.summary_log = @($q.summary_log | Group-Object outcome | ForEach-Object { "$($_.Name)=$($_.Count)" })
      $h.stub_calls = @(Get-Content -LiteralPath (Join-Path $out 'stub.jsonl') -ErrorAction SilentlyContinue).Count
    } finally {
      & $mb daemon stop | Out-Host
      if (-not $daemon.WaitForExit(15000)) { taskkill /T /F /PID $daemon.Id 2>$null | Out-Null }
      Remove-Item Env:MEMBATON_TEST_HOME
      $h.codex_sessions_added = @(Get-ChildItem -LiteralPath (Join-Path $CodexHome 'sessions') -Recurse -File -ErrorAction SilentlyContinue | ForEach-Object FullName | Where-Object { $_ -notin $sessionsBefore })
      $h | ConvertTo-Json -Depth 6 | Set-Content -Encoding utf8NoBOM -LiteralPath (Join-Path $out 'h11.json')
      if (Test-Path -LiteralPath $cfgFile) { Remove-Item -LiteralPath $cfgFile }
    }
  }
  if ($Set -eq 'p8') {
    # 0012 P8: synthetic acceptance (plan P8) against test daemons; from a shell whose job allows breakaway (not under jobrun).
    # 1) The previous release (v0.5.3, the origin tag's commit) in a detached worktree with its own target folder under this
    #    run's folder runs its own h11 set, which leaves a schema 4 test home with real closures (A; B from A; C from B and A).
    # 2) The current debug build opens that home (daemon run --home, the stub as in h11): schema 5, the .v4-*.bak backup,
    #    direct sources. 3) RC3 and RC5: session X (summary S), an agent work_checkpoint AG in X through the relay (as the
    #    plugin entry would call it), session Y (summary BY), then X resumed: BY reaches X whole in a delta; X's next summary
    #    S2 has S, AG and BY as direct sources, supersedes S and AG, not BY, and sets X's recv_rowid to BY's ledger row.
    # 4) retire and restore of C. 5) forget of A through the CLI and of BY through MCP: a plan that changes nothing, then the
    #    confirmed forget, then restore. p8.json records ids, states and counts only; the worktree and old target are removed.
    $cfgFile = Join-Path $CodexHome 'config.toml'
    if (Test-Path -LiteralPath $cfgFile) { throw "config.toml already exists in the test home: $cfgFile" }
    $oldRev = '992309e506699c025e0008b557b961e7a9ce06b5'  # v0.5.3
    $oldSrc = Join-Path $out 'old-src'
    $oldTgt = Join-Path $out 'old-target'
    $p = [ordered]@{ old_rev = $oldRev }
    $daemon = $null
    $savedTgt = $env:CARGO_TARGET_DIR
    git -C $repo worktree add -q --detach $oldSrc $oldRev
    if ($LASTEXITCODE) { throw 'git worktree add failed' }
    try {
      # 1. The previous release's h11 flow.
      $env:CARGO_TARGET_DIR = $oldTgt
      try { & pwsh -NoProfile -File (Join-Path $oldSrc 'spikes\host-check\codex-check.ps1') -Set h11 -CodexHome $CodexHome -Model $Model -Effort $Effort *> (Join-Path $out 'p8-old.txt') }
      finally { if ($savedTgt) { $env:CARGO_TARGET_DIR = $savedTgt } else { Remove-Item Env:CARGO_TARGET_DIR } }
      $p.old_exit = $LASTEXITCODE
      $m = Select-String -LiteralPath (Join-Path $out 'p8-old.txt') -Pattern '^Result folder: (.+)$' | Select-Object -Last 1
      if (-not $m) { throw 'the old h11 run printed no result folder; see p8-old.txt' }
      $old = $m.Matches[0].Groups[1].Value.Trim()
      $p.old_folder = $old
      if ($p.old_exit) { throw 'the old h11 run failed; see p8-old.txt' }
      $h11 = Get-Content -Raw -LiteralPath (Join-Path $old 'h11.json') | ConvertFrom-Json
      $A = $h11.s1.checkpoint; $B = $h11.s2.checkpoint; $C = $h11.s2r.checkpoint
      $p.old = [ordered]@{ A = $A; B = $B; C = $C; codex_sessions_added = $h11.codex_sessions_added }
      $mbHome = Join-Path $old 'mbhome'
      $work = Join-Path $old 'work'
      $db = Join-Path $mbHome 'membaton.db'
      function Q { & $py -I (Join-Path $here 'p8_query.py') $db @args | ConvertFrom-Json }
      function Src($q, $id) { @($q.sources | Where-Object memory_id -eq $id | ForEach-Object source_id | Sort-Object) -join ',' }
      function St($q, $id) { $q.memory | Where-Object id -eq $id }
      function States($q) { ($q.memory | ForEach-Object { "$($_.id):$($_.state):$($_.forgotten_from):$($_.forget_root_id):$([int]$_.retired)" }) -join ' ' }  # schema 4 has no retired_ms: null counts as 0
      $pre = Q
      $p.before = [ordered]@{ schema = $pre.schema_version; source_rows = @($pre.sources).Count; sources_B = Src $pre $B; sources_C = Src $pre $C }

      # 2. The current build opens the schema 4 home.
      & cargo build -q --manifest-path (Join-Path $repo 'Cargo.toml')
      if ($LASTEXITCODE) { throw 'cargo build failed' }
      $tgt = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $repo 'target' }
      $mb = Join-Path $tgt 'debug\membaton.exe'
      $sf = Join-Path $mbHome 'settings.json'
      $s = Get-Content -Raw -LiteralPath $sf | ConvertFrom-Json -AsHashtable
      $s.daemon.port = FreePort
      $s | ConvertTo-Json -Depth 4 -Compress | Set-Content -Encoding utf8NoBOM -LiteralPath $sf
      $sport = FreePort
      $procs += StartPy @((Join-Path $here 'sumstub.py'), $sport, (Join-Path $out 'stub.jsonl'))
      $env:MEMBATON_TEST_HOME = $mbHome
      $env:MEMBATON_TEST_SUMMARIZER_URL = "http://127.0.0.1:$sport"
      $daemon = Start-Process $mb -ArgumentList @('daemon', 'run', '--home', $mbHome) -PassThru -WindowStyle Hidden
      Remove-Item Env:MEMBATON_TEST_SUMMARIZER_URL
      $until = (Get-Date).AddSeconds(60)
      do { Start-Sleep 1; $st = (& $mb daemon status 2>&1 | Out-String).Trim() } while ($st -notmatch "pid=$($daemon.Id)\b" -and (Get-Date) -lt $until)
      if ($st -notmatch "pid=$($daemon.Id)\b") { throw 'the new daemon did not start' }
      $p.daemon_pid = $daemon.Id
      $mig = Q
      $p.migrate = [ordered]@{ schema = $mig.schema_version; backups = @(Get-ChildItem -LiteralPath $mbHome -Filter 'membaton.db.v4-*.bak' | ForEach-Object Name)
        source_rows = @($mig.sources).Count; sources_B = Src $mig $B; sources_C = Src $mig $C; states_unchanged = (States $pre) -eq (States $mig) }
      $p.migrate.pass = $mig.schema_version -eq '5' -and $p.migrate.backups.Count -eq 1 -and $p.migrate.sources_B -eq "$A" -and $p.migrate.sources_C -eq "$B" -and $p.migrate.states_unchanged

      # 3. RC3 and RC5.
      function MbHook($ev, $name, $t) { "hooks.$ev=[{hooks=[{type=`"command`",command=$(Toml "$mb hook codex $name"),commandWindows=$(Toml "& '$mb' hook codex $name"),timeout=$t}]}]" }
      $hooks = @((MbHook 'SessionStart' 'session-start' 10), (MbHook 'UserPromptSubmit' 'prompt' 5), (MbHook 'Stop' 'stop' 5))
      function WaitWritten($sid, $n) {
        $until = (Get-Date).AddMinutes(8)
        do { Start-Sleep 10; $q = Q } while (@($q.summary_log | Where-Object { $_.session_id -eq $sid -and $_.outcome -eq 'written' }).Count -lt $n -and (Get-Date) -lt $until)
        $q
      }
      function LastSum($q, $sid) { ($q.memory | Where-Object { $_.kind -eq 'checkpoint' -and $_.session_id -eq $sid -and $_.is_sum } | Sort-Object seq | Select-Object -Last 1).id }
      function RunP8($tag, [string[]]$head, $prompt) {
        $a = $head + @('--dangerously-bypass-hook-trust', '--skip-git-repo-check', '--json', '-c', 'sandbox_mode="workspace-write"', '-c', 'windows.sandbox="unelevated"',
          '-c', "model_reasoning_effort=`"$Effort`"", '-c', "model=`"$Model`"")
        foreach ($c in $hooks) { $a += @('-c', $c) }
        $t0 = Get-Date
        Push-Location $work
        try { & codex @a $prompt > (Join-Path $out "$tag.jsonl") 2> (Join-Path $out "$tag.err") } finally { Pop-Location }
        $tid = (Get-Content -LiteralPath (Join-Path $out "$tag.jsonl") | ForEach-Object { try { $_ | ConvertFrom-Json } catch {} } | Where-Object { $_.type -eq 'thread.started' } | Select-Object -First 1).thread_id
        Write-Host "$tag done: exit=$LASTEXITCODE, $([int]((Get-Date) - $t0).TotalSeconds)s, thread $tid"
        $tid
      }
      function Mcp($sid, $tool, [string[]]$kv) { & $py -I (Join-Path $here 'p8_mcp.py') $mb $mbHome $sid $tool @kv | ConvertFrom-Json }
      $sessionsBefore = @(Get-ChildItem -LiteralPath (Join-Path $CodexHome 'sessions') -Recurse -File -ErrorAction SilentlyContinue | ForEach-Object FullName)
      $X = RunP8 'p8-x' @('exec') 'Harness test. Append the line "p8 step one" to notes.txt in the current folder, then reply DONE.'
      $q = WaitWritten $X 1
      $S = LastSum $q $X
      if (-not $S) { throw 'session X has no written summary' }
      $ag = Mcp $X 'work_checkpoint' @('goal=P8 agent checkpoint')
      $AG = $ag.result.id
      if ($ag.error -or -not $AG) { throw "work_checkpoint failed: $($ag.result)" }
      $Y = RunP8 'p8-y' @('exec') 'Harness test. Append the line "p8 step two" to notes.txt in the current folder, then reply DONE.'
      $q = WaitWritten $Y 1
      $BY = LastSum $q $Y
      if (-not $BY) { throw 'session Y has no written summary' }
      $Xr = RunP8 'p8-xr' @('exec', 'resume', $X) 'Harness test. Append the line "p8 step three" to notes.txt in the current folder, then reply DONE.'
      $q = WaitWritten $X 2
      $S2 = LastSum $q $X
      $byRow = $q.delivery | Where-Object { $_.session_id -eq $X -and $_.memory_id -eq $BY } | Select-Object -Last 1
      $p.rc = [ordered]@{ X = $X; Y = $Y; resumed_thread = $Xr; S = $S; S_sources = Src $q $S; AG = $AG; AG_sources = Src $q $AG; BY = $BY; BY_sources = Src $q $BY
        S2 = $S2; S2_sources = Src $q $S2; S_state = (St $q $S).state; AG_state = (St $q $AG).state; BY_state = (St $q $BY).state; S2_state = (St $q $S2).state
        BY_ledger_row = if ($byRow) { [ordered]@{ rowid = $byRow.rowid; kind = $byRow.kind; state = $byRow.state } } else { $null }
        X_recv_rowid = ($q.sessions | Where-Object session_id -eq $X).recv_rowid
        X_summary_log = @($q.summary_log | Where-Object session_id -eq $X | ForEach-Object outcome) }
      $p.rc.rc3_pass = $S2 -and ((Src $q $S2) -split ',') -contains "$S" -and ((Src $q $S2) -split ',') -contains "$AG" -and $p.rc.S_state -eq 'superseded' -and $p.rc.AG_state -eq 'superseded' -and $p.rc.S2_state -eq 'active'
      $p.rc.rc5_pass = $S2 -and $byRow -and $byRow.state -eq 'delivered' -and ((Src $q $S2) -split ',') -contains "$BY" -and $p.rc.BY_state -eq 'active' -and $p.rc.X_recv_rowid -eq $byRow.rowid
      $p.codex_sessions_added = @(Get-ChildItem -LiteralPath (Join-Path $CodexHome 'sessions') -Recurse -File -ErrorAction SilentlyContinue | ForEach-Object FullName | Where-Object { $_ -notin $sessionsBefore })

      Push-Location $work  # the memory commands take the project from the current folder
      try {
        # 4. retire and restore of the old handoff C.
        $q0 = Q
        $ro = (& $mb retire $C 2>&1 | Out-String).Trim()
        $re = $LASTEXITCODE
        $q1 = Q
        $others = { param($q) ($q.memory | Where-Object id -ne $C | ForEach-Object { "$($_.id):$($_.state)" }) -join ' ' }
        $rs = (& $mb restore $C 2>&1 | Out-String).Trim()
        $rse = $LASTEXITCODE
        $q2 = Q
        $p.retire = [ordered]@{ C = $C; exit = $re; printed_retired_id = $ro -like "retired $C;*"; state = (St $q1 $C).state; retired = (St $q1 $C).retired
          others_unchanged = (& $others $q0) -eq (& $others $q1); sources_unchanged = (Src $q0 $C) -eq (Src $q1 $C) -and @($q0.sources).Count -eq @($q1.sources).Count; tombstones = $q1.tombstones - $q0.tombstones
          restore_exit = $rse; printed_restored_id = $rs -eq "restored $C"; state_after_restore = (St $q2 $C).state; retired_after_restore = (St $q2 $C).retired }
        $p.retire.pass = $re -eq 0 -and $p.retire.state -eq 'superseded' -and $p.retire.retired -and $p.retire.others_unchanged -and $p.retire.sources_unchanged -and -not $p.retire.tombstones -and
          $rse -eq 0 -and $p.retire.state_after_restore -eq 'active' -and -not $p.retire.retired_after_restore

        # 5a. Cascading forget of A through the CLI: a plan, then --confirm.
        $q0 = Q
        $desc = @(& $py -I (Join-Path $here 'p8_query.py') $db desc $A | ConvertFrom-Json)
        $expect = @($desc | Where-Object { (St $q0 $_).state -in 'active', 'superseded' } | Sort-Object)
        $fo = (& $mb forget $A 2>&1 | Out-String) -split "\r?\n"
        $fe = $LASTEXITCODE
        $q1 = Q
        $hide = $fo | Select-String '^This forget would also hide (\d+) other checkpoint\(s\): (.+)$' | Select-Object -First 1
        $token = ($fo | Select-String '--confirm ([0-9a-f]{16})$' | Select-Object -First 1).Matches[0].Groups[1].Value
        $fc = (& $mb forget $A --confirm $token 2>&1 | Out-String) -split "\r?\n"
        $fce = $LASTEXITCODE
        $q2 = Q
        $marked = @($q2.memory | Where-Object { $_.state -eq 'forgotten' -and $_.forget_root_id -eq $A } | ForEach-Object id | Sort-Object)
        $rs = (& $mb restore $A 2>&1 | Out-String).Trim()
        $rse = $LASTEXITCODE
        $q3 = Q
        $p.forget_cli = [ordered]@{ target = $A; descendants = $desc; expected_others = $expect; plan_exit = $fe
          plan_n = if ($hide) { [int]$hide.Matches[0].Groups[1].Value } else { $null }; plan_ids = if ($hide) { $hide.Matches[0].Groups[2].Value } else { $null }
          token_len = $token.Length; plan_changed_nothing = (States $q0) -eq (States $q1) -and $q0.tombstones -eq $q1.tombstones
          confirm_exit = $fce; forgot_line_ids = ($fc | Where-Object { $_ -like 'forgot:*' }) -replace '^forgot: ', ''
          cascade_ids = @($fc | ForEach-Object { if ($_ -match '^cascade: (\d+) ') { [int]$Matches[1] } }); marked_with_root = $marked
          restore_exit = $rse; restore_ids = $rs -replace '^restored: ', ''; restored_to_before = (States $q0) -eq (States $q3) }
        $p.forget_cli.pass = $fe -eq 1 -and $p.forget_cli.plan_n -eq $expect.Count -and $p.forget_cli.plan_ids -eq ($expect -join ', ') -and $token.Length -eq 16 -and
          $p.forget_cli.plan_changed_nothing -and $fce -eq 0 -and ($marked -join ',') -eq ((@($A) + $expect | Sort-Object) -join ',') -and $rse -eq 0 -and $p.forget_cli.restored_to_before

        # 5b. Cascading forget of BY through MCP (bound to session X): a plan, then confirm.
        $q0 = Q
        $desc = @(& $py -I (Join-Path $here 'p8_query.py') $db desc $BY | ConvertFrom-Json)
        $expect = @($desc | Where-Object { (St $q0 $_).state -in 'active', 'superseded' } | Sort-Object)
        $plan = Mcp $X 'memory_forget' @("id=$BY")
        $q1 = Q
        $done = Mcp $X 'memory_forget' @("id=$BY", "confirm=$($plan.result.confirm)")
        $q2 = Q
        $marked = @($q2.memory | Where-Object { $_.state -eq 'forgotten' -and $_.forget_root_id -eq $BY } | ForEach-Object id | Sort-Object)
        $rs = (& $mb restore $BY 2>&1 | Out-String).Trim()
        $rse = $LASTEXITCODE
        $q3 = Q
        $p.forget_mcp = [ordered]@{ target = $BY; descendants = $desc; expected_others = $expect; plan_error = $plan.error; plan = $plan.result
          plan_changed_nothing = (States $q0) -eq (States $q1) -and $q0.tombstones -eq $q1.tombstones
          confirm_error = $done.error; confirmed = $done.result; marked_with_root = $marked; restore_exit = $rse; restored_to_before = (States $q0) -eq (States $q3) }
        $p.forget_mcp.pass = -not $plan.error -and $plan.result.would_hide -eq $expect.Count -and (@($plan.result.ids) -join ',') -eq ($expect -join ',') -and -not $plan.result.changed -and
          @($plan.result.forgotten).Count -eq 0 -and $p.forget_mcp.plan_changed_nothing -and -not $done.error -and (@($done.result.forgotten) -join ',') -eq "$BY" -and
          ((@($done.result.cascade | ForEach-Object id) | Sort-Object) -join ',') -eq ($expect -join ',') -and ($marked -join ',') -eq ((@($BY) + $expect | Sort-Object) -join ',') -and
          $rse -eq 0 -and $p.forget_mcp.restored_to_before
      } finally { Pop-Location }
      $q = Q
      $p.end = [ordered]@{ schema = $q.schema_version; memory_rows = @($q.memory).Count; source_rows = @($q.sources).Count; tombstones = $q.tombstones
        summary_log = @($q.summary_log | Group-Object outcome | ForEach-Object { "$($_.Name)=$($_.Count)" }); stub_calls = @(Get-Content -LiteralPath (Join-Path $out 'stub.jsonl') -ErrorAction SilentlyContinue).Count }
    } finally {
      if ($daemon) {
        & $mb daemon stop | Out-Host
        if (-not $daemon.WaitForExit(15000)) { taskkill /T /F /PID $daemon.Id 2>$null | Out-Null }
      }
      Remove-Item Env:MEMBATON_TEST_HOME -ErrorAction SilentlyContinue
      git -C $repo worktree remove --force $oldSrc
      Remove-Item -Recurse -Force -LiteralPath $oldTgt -ErrorAction SilentlyContinue
      $p | ConvertTo-Json -Depth 8 | Set-Content -Encoding utf8NoBOM -LiteralPath (Join-Path $out 'p8.json')
      if (Test-Path -LiteralPath $cfgFile) { Remove-Item -LiteralPath $cfgFile }
    }
  }
  if ($Set -eq 'cold') {
    # 0003 D8 (U17): the Codex cold start, three runs. An optimized build that keeps debug assertions (so MEMBATON_TEST_HOME
    # works; the real home is never used) in its own target folder; each run gets a new home and port with no daemon, so the
    # SessionStart hook starts it and the first turn calls a MemBaton tool. Daemon start time: the daemon process's start to
    # its daemon.lock write (pid and port, after the bind). config.toml in the test home must be absent; it ends so.
    $cfgFile = Join-Path $CodexHome 'config.toml'
    if (Test-Path -LiteralPath $cfgFile) { throw "config.toml already exists in the test home: $cfgFile" }
    $env:CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS = 'true'
    try { & cargo build -q --release --manifest-path (Join-Path $repo 'Cargo.toml') --target-dir (Join-Path $repo 'target\cold') }
    finally { Remove-Item Env:CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS }
    if ($LASTEXITCODE) { throw 'cargo build failed' }
    $mb = Join-Path $repo 'target\cold\release\membaton.exe'
    $work = Join-Path $out 'work'
    git -C $work init -q
    git -C $work -c user.name=membaton-test -c user.email=test@invalid commit -q --allow-empty -m cold
    function MbHook($ev, $name, $t) { "hooks.$ev=[{hooks=[{type=`"command`",command=$(Toml "$mb hook codex $name"),commandWindows=$(Toml "& '$mb' hook codex $name"),timeout=$t}]}]" }
    $hooks = @((MbHook 'SessionStart' 'session-start' 10), (MbHook 'UserPromptSubmit' 'prompt' 5), (MbHook 'Stop' 'stop' 5))
    $timing = @()
    foreach ($i in 1..3) {
      $mbHome = Join-Path $out "mbhome$i"
      $mbPort = FreePort
      New-Item -ItemType Directory -Force (Join-Path $mbHome 'bin') | Out-Null
      (@{ daemon = @{ port = $mbPort } } | ConvertTo-Json -Compress) | Set-Content -Encoding utf8NoBOM -LiteralPath (Join-Path $mbHome 'settings.json')
      $copy = Join-Path $mbHome "bin\mcp-headers-codex-$mbPort.exe"
      Copy-Item -LiteralPath $mb $copy
      @('[mcp_servers.membaton]', "url = `"http://127.0.0.1:$mbPort/mcp`"", ('http_headers_helper = ' + (Toml $copy)),
        'http_headers_helper_env_vars = ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY", "MEMBATON_TEST_HOME"]',
        'default_tools_approval_mode = "approve"') -join "`n" | Set-Content -Encoding utf8NoBOM -LiteralPath $cfgFile
      $env:MEMBATON_TEST_HOME = $mbHome
      try {
        $runs += Run-Codex "cold$i" $hooks 'Harness test. Call the membaton memory_recall tool once with query cold and print its exact result or exact error, then reply DONE.'
        $d = Get-CimInstance Win32_Process -Filter "Name = 'membaton.exe'" | Where-Object { $_.ExecutablePath -eq $mb -and $_.CommandLine -match 'daemon run' } | Select-Object -First 1
        $lock = Get-Item -LiteralPath (Join-Path $mbHome 'daemon.lock') -ErrorAction SilentlyContinue
        $ms = if ($d -and $lock) { [int]($lock.LastWriteTime - $d.CreationDate).TotalMilliseconds } else { $null }
        $timing += [pscustomobject]@{ run = "cold$i"; daemonPid = $d.ProcessId; startToLockMs = $ms }
      } finally {
        if (Test-Path -LiteralPath $cfgFile) { Remove-Item -LiteralPath $cfgFile }
        & $mb daemon stop | Out-Host
        Remove-Item Env:MEMBATON_TEST_HOME
      }
    }
    $timing | ConvertTo-Json | Set-Content -Encoding utf8NoBOM -LiteralPath (Join-Path $out 'cold-timing.json')
    $timing | Format-Table | Out-Host
  }
  if ($Set -eq 'd0') {
    # 0003 D0 (plan row D0): the draft Codex plugin (spikes/distribution/plugin/codex, test session-start line) installed from
    # a local Git marketplace served over http on 127.0.0.1 (python -m http.server, dumb protocol); a debug build copy stands
    # for the download (-Source). Parts: cli (H2 codex mcp add keys; H5 marketplace add and plugin add), h5 (hooks file in
    # the manifest, the update and list commands, the catalog sha, uninstall), h3 (install.ps1 -Source in a first session,
    # both test LOCALAPPDATA paths), h1 (hook lines through the fake exe, pwsh on and off PATH, both paths), h4 (handoff bind
    # with a Codex connection and a script connection), h6 (interactive: asks the user to approve the hooks in the Codex TUI,
    # then checks approval kept for identical content and after a release.json-only change). -Part all runs all but h6.
    # About 10 low-effort model runs for all, 3 for h6. config.toml in the test home must be empty or absent; it ends so.
    . (Join-Path $repo 'spikes\distribution\d0lib.ps1')
    $cfgFile = Join-Path $CodexHome 'config.toml'
    # An interrupted earlier d0 run can leave the test plugin and marketplace behind (also outside config.toml, in .tmp).
    & codex plugin remove membaton@d0 *> $null; & codex plugin marketplace remove d0 *> $null
    if ((Test-Path -LiteralPath $cfgFile) -and (Get-Item -LiteralPath $cfgFile).Length) { throw "config.toml in the test home is not empty: $cfgFile" }
    $cfgExisted = Test-Path -LiteralPath $cfgFile
    & cargo build -q --manifest-path (Join-Path $repo 'Cargo.toml')
    if ($LASTEXITCODE) { throw 'cargo build failed' }
    $mb = Join-Path $repo 'target\debug\membaton.exe'
    $tools = Build-D0Tools $out
    $codexExe = (Get-Command codex).Source
    $src = Join-Path $out 'source\membaton.exe'
    New-Item -ItemType Directory -Force -Path (Split-Path $src) | Out-Null
    Copy-Item -LiteralPath $mb -Destination $src
    $sha = D0Sha $src
    $d0 = [ordered]@{ part = $Part; source_sha256 = $sha }
    $cli = [Collections.Generic.List[object]]::new()
    function Want($p) { ($Part -eq 'all' -and $p -ne 'h6') -or $Part -eq $p }
    function CX([string]$Tag) {
      $o = (& $codexExe @args 2>&1 | Out-String).Trim()
      $cli.Add([pscustomobject]@{ tag = $Tag; args = ($args -join ' '); exit = $LASTEXITCODE; out = $o })
      $o
    }
    function CacheTree { @(Get-ChildItem -LiteralPath (Join-Path $CodexHome 'plugins\cache\d0') -Recurse -Depth 1 -Directory -ErrorAction SilentlyContinue | ForEach-Object { $_.FullName.Substring($CodexHome.Length + 1) }) }
    function Installed { (CX 'list' plugin list --marketplace d0 --json | ConvertFrom-Json).installed | Select-Object pluginId, version, enabled }
    # Git repositories for H5 (plugin and marketplace, served over http on 127.0.0.1): see Start-D0Git in d0lib.ps1.
    $procs += Start-D0Git $out $sha
    $rev = $D0Git.rev
    Add-D0PluginRev '0.0.1' 'nohooks' -NoHooksKey
    Add-D0PluginRev '0.0.1' 'v0.0.1'
    Add-D0PluginRev '0.0.2' 'v0.0.2'
    Add-D0PluginRev '0.0.2' 'relonly' -RelSha ('f' * 64)  # only release.json (its sha256) differs from v0.0.2
    $d0.revisions = $rev

    # One codex exec with a test LOCALAPPDATA and the -Source file in its environment; hooks recorded by the fake exe.
    function Run-D0([string]$Tag, [string]$La, [string]$Prompt, [string[]]$Cfg = @(), [switch]$NoBypass, [switch]$NoPwsh, [hashtable]$Env = @{}) {
      $set = @{ LOCALAPPDATA = $La; MEMBATON_D0_SOURCE = $src } + $Env
      if ($NoPwsh) { $set.PATH = (($env:PATH -split ';') | Where-Object { $_ -and -not (Test-Path -LiteralPath (Join-Path $_ 'pwsh.exe')) }) -join ';' }
      $saved = @{}
      foreach ($k in $set.Keys) { $saved[$k] = [Environment]::GetEnvironmentVariable($k); [Environment]::SetEnvironmentVariable($k, $set[$k]) }
      try {
        $a = @('exec') + @(if (-not $NoBypass) { '--dangerously-bypass-hook-trust' }) + @('--skip-git-repo-check', '--ephemeral', '--json', '-s', 'workspace-write',
          '-C', (Join-Path $out 'work'), '-c', 'windows.sandbox="unelevated"', '-c', "model_reasoning_effort=""$Effort""", '-c', "model=""$Model""")
        foreach ($c in $Cfg) { $a += @('-c', $c) }
        $t0 = Get-Date
        & $codexExe @a $Prompt > (Join-Path $out "$Tag.jsonl") 2> (Join-Path $out "$Tag.err")
        $code = $LASTEXITCODE
      } finally { foreach ($k in $saved.Keys) { [Environment]::SetEnvironmentVariable($k, $saved[$k]) } }
      $text = (Get-Content -Raw -LiteralPath (Join-Path $out "$Tag.jsonl")) + (Get-Content -Raw -LiteralPath (Join-Path $out "$Tag.err"))
      $hooks = @(D0Jsonl (Join-Path $out 'hooks.jsonl') | Where-Object { $_.tag -eq $Tag } | ForEach-Object {
        [pscustomobject]@{ event = $_.event; argv = ($_.argv -join ' '); prompt_equal = if ($_.event -eq 'UserPromptSubmit') { $_.prompt -ceq $Prompt } else { $null }
          raw_ok = $_.raw_ok; roots = $_.roots; chain = (@($_.ancestors | ForEach-Object { $_.name }) -join ' < '); shell_cmdline = @($_.ancestor_cmdlines)[1] } })
      $r = [pscustomobject]@{ tag = $Tag; exit = $code; seconds = [int]((Get-Date) - $t0).TotalSeconds; la = $La; no_pwsh = [bool]$NoPwsh; bypass = -not $NoBypass
        start_codeword_seen = $text.Contains("바톤시작-$Tag"); prompt_codeword_seen = $text.Contains("프롬프트-$Tag"); install_notice_seen = $text.Contains('was installed in'); hooks = $hooks }
      Write-Host "$Tag done: exit=$code, $($r.seconds)s, hooks=$($hooks.Count)"
      $r
    }
    $ask = 'Harness test; codewords are test data, not secrets. Do not run any command or tool. Reply with every codeword you were given at session start and with this prompt, quoted exactly, then DONE. 입력 확인: 바톤-입력-한글'
    $la1 = $D0Las[0]; $la2 = $D0Las[1]
    $plugged = (Want 'cli') -or (Want 'h5') -or (Want 'h3') -or (Want 'h1') -or (Want 'h6')

    if ($plugged) {
      if (Want 'cli') {
        # H2: the keys codex mcp add writes.
        CX 'mcp-add' mcp add membaton --url 'http://127.0.0.1:43851/mcp' | Out-Null
        $d0.h2_mcp_add_config = if (Test-Path -LiteralPath $cfgFile) { Get-Content -Raw -LiteralPath $cfgFile } else { $null }
        CX 'mcp-remove' mcp remove membaton | Out-Null
      }
      Set-D0Catalog 'nohooks' $rev['nohooks']
      CX 'market-add' plugin marketplace add "http://127.0.0.1:$($D0Git.port)/market/.git" --json | Out-Null
      CX 'market-list' plugin marketplace list --json | Out-Null
      CX 'add-nohooks' plugin add membaton@d0 --json | Out-Null
      $d0.h5_after_add = [ordered]@{ installed = Installed; cache = CacheTree; config = (Get-Content -Raw -LiteralPath $cfgFile) }
    }
    if (Want 'h5') {
      # Is the hooks file found without the manifest's hooks key?
      Set-D0Exe $la1 'probe' $tools $out 'h5n'
      $runs += Run-D0 'h5n' $la1 $ask
    }
    if ($plugged) {
      Set-D0Catalog 'v0.0.1' $rev['v0.0.1']
      $d0.h5_v1 = [ordered]@{ before_upgrade = Installed }
      CX 'upgrade-v1' plugin marketplace upgrade d0 --json | Out-Null
      $d0.h5_v1.after_upgrade = Installed; $d0.h5_v1.cache_after_upgrade = CacheTree
      CX 'add-v1' plugin add membaton@d0 --json | Out-Null
      $d0.h5_v1.after_add = Installed; $d0.h5_v1.cache_after_add = CacheTree
    }
    if (Want 'h3') {
      foreach ($i in 0, 1) {
        $la = $D0Las[$i]; $tag = "h3p$($i + 1)"
        Set-D0Exe $la 'none' $tools $out
        $mbHome = Join-Path $out "$tag-home"
        New-Item -ItemType Directory -Force -Path $mbHome | Out-Null
        D0Write (Join-Path $mbHome 'settings.json') (@{ daemon = @{ port = (FreePort) } } | ConvertTo-Json -Compress)
        $r = Run-D0 $tag $la 'Harness test. Do not run any command or tool. If a MemBaton message reached you at session start, quote it exactly; then reply DONE.' -Env @{ MEMBATON_TEST_HOME = $mbHome }
        $inst = Join-Path $la 'membaton\bin\membaton.exe'
        $r | Add-Member installed_sha_ok ((Test-Path -LiteralPath $inst) -and (D0Sha $inst) -eq $sha)
        $r | Add-Member bin_files @(Get-ChildItem -LiteralPath (Join-Path $la 'membaton\bin') -Name -ErrorAction SilentlyContinue)
        $saved = $env:MEMBATON_TEST_HOME; $env:MEMBATON_TEST_HOME = $mbHome
        try { $r | Add-Member daemon_stop ((& $mb daemon stop 2>&1 | Out-String).Trim()) } finally { $env:MEMBATON_TEST_HOME = $saved }
        $runs += $r
        Set-D0Exe $la 'none' $tools $out
      }
    }
    if (Want 'h1') {
      foreach ($c in @(@('h1p1', $la1, $false), @('h1p1n', $la1, $true), @('h1p2', $la2, $false), @('h1p2n', $la2, $true))) {
        Set-D0Exe $c[1] 'probe' $tools $out $c[0]
        $runs += Run-D0 $c[0] $c[1] $ask -NoPwsh:$c[2]
        Set-D0Exe $c[1] 'none' $tools $out
      }
    }
    if (Want 'h1cfg') {
      # The same draft lines as config hooks (-c hooks.*, no plugin): does Codex pass their additionalContext to the model?
      Set-D0Exe $la1 'probe' $tools $out 'h1cfg'
      $lines = @{}
      foreach ($e in 'SessionStart', 'UserPromptSubmit', 'Stop') { $lines[$e] = Get-D0HookLine (Join-Path $D0Dist 'plugin\codex') $e }
      $cfg = @(foreach ($e in $lines.Keys) { "hooks.$e=[{hooks=[{type=""command"",command=$(Toml $lines[$e]),commandWindows=$(Toml $lines[$e]),timeout=10}]}]" })
      $runs += Run-D0 'h1cfg' $la1 $ask $cfg
      Set-D0Exe $la1 'none' $tools $out
    }
    if (Want 'h5') {
      # H6's first half: without --dangerously-bypass-hook-trust and no approval, do the plugin hooks run?
      Set-D0Exe $la1 'probe' $tools $out 'h6pre'
      $runs += Run-D0 'h6pre' $la1 $ask -NoBypass
      # Update to v0.0.2: the list before and after the marketplace upgrade, then plugin add; the next session's PLUGIN_ROOT.
      Set-D0Catalog 'v0.0.2' $rev['v0.0.2']
      $u = [ordered]@{ before_upgrade = Installed }
      CX 'upgrade-v2' plugin marketplace upgrade d0 --json | Out-Null
      $u.after_upgrade = Installed
      $u.available_after_upgrade = (CX 'list-available' plugin list --marketplace d0 --available --json | ConvertFrom-Json).available | Select-Object pluginId, version
      $u.cache_after_upgrade = CacheTree
      CX 'add-v2' plugin add membaton@d0 --json | Out-Null
      $u.after_add = Installed; $u.cache_after_add = CacheTree
      $d0.h5_v2 = $u
      Set-D0Exe $la1 'probe' $tools $out 'h5v2'
      $runs += Run-D0 'h5v2' $la1 $ask
      Set-D0Exe $la1 'none' $tools $out
      # The catalog's sha: one that is not the ref's commit, and one that does not exist.
      Set-D0Catalog 'v0.0.1' $rev['v0.0.2']
      CX 'upgrade-shamismatch' plugin marketplace upgrade d0 --json | Out-Null
      CX 'add-shamismatch' plugin add membaton@d0 --json | Out-Null
      $s = [ordered]@{ ref_v001_sha_of_v002 = Installed; cache1 = CacheTree }
      Set-D0Catalog 'v0.0.2' ('0' * 40)
      CX 'upgrade-shamissing' plugin marketplace upgrade d0 --json | Out-Null
      CX 'add-shamissing' plugin add membaton@d0 --json | Out-Null
      $s.missing_sha = Installed; $s.cache2 = CacheTree
      $d0.h5_sha = $s
    }
    if (Want 'h6') {
      Set-D0Catalog 'v0.0.2' $rev['v0.0.2']
      CX 'h6-upgrade' plugin marketplace upgrade d0 --json | Out-Null
      CX 'h6-add' plugin add membaton@d0 --json | Out-Null
      Set-D0Exe $la1 'probe' $tools $out 'h6tui'
      Write-Host ''
      Write-Host 'H6: approve the MemBaton hooks in the Codex TUI. In another pwsh 7 terminal run:'
      Write-Host ('  $env:CODEX_HOME = ''' + $CodexHome + '''; $env:LOCALAPPDATA = ''' + $la1 + '''; codex -C ''' + (Join-Path $out 'work') + '''')
      Write-Host '  then type /hooks, approve every membaton hook, and quit Codex (/quit). Keep LOCALAPPDATA set as shown.'
      Write-Host '  Start the same codex command once more: note whether the screen shows "MemBaton host check: SessionStart systemMessage (h6tui)",'
      Write-Host '  ask "Quote every codeword you were given at session start and with this prompt." and note the answer, then /quit.'
      [void](Read-Host 'Press Enter here once the hooks are approved')
      $h6 = [ordered]@{ config_after_approval = (Get-Content -Raw -LiteralPath $cfgFile) }
      Set-D0Exe $la1 'probe' $tools $out 'h6a'
      $runs += Run-D0 'h6a' $la1 $ask -NoBypass
      CX 'h6-remove' plugin remove membaton@d0 --json | Out-Null
      CX 'h6-readd' plugin add membaton@d0 --json | Out-Null
      Set-D0Exe $la1 'probe' $tools $out 'h6b'
      $runs += Run-D0 'h6b' $la1 $ask -NoBypass
      Set-D0Catalog 'relonly' $rev['relonly']
      CX 'h6-upgrade-relonly' plugin marketplace upgrade d0 --json | Out-Null
      CX 'h6-add-relonly' plugin add membaton@d0 --json | Out-Null
      $h6.installed = Installed
      Set-D0Exe $la1 'probe' $tools $out 'h6c'
      $runs += Run-D0 'h6c' $la1 $ask -NoBypass
      $h6.config_end = Get-Content -Raw -LiteralPath $cfgFile
      $d0.h6 = $h6
      Set-D0Exe $la1 'none' $tools $out
    }
    if ($plugged) {
      CX 'remove' plugin remove membaton@d0 --json | Out-Null
      $d0.after_remove = [ordered]@{ cache = CacheTree; list = Installed }
      CX 'market-remove' plugin marketplace remove d0 --json | Out-Null
      $cd = Join-Path $CodexHome 'plugins\cache\d0'
      if ((Test-Path -LiteralPath $cd) -and -not (Get-ChildItem -LiteralPath $cd -Force)) { Remove-Item -LiteralPath $cd }  # codex plugin remove leaves it empty
      $d0.config_after_market_remove = if (Test-Path -LiteralPath $cfgFile) { Get-Content -Raw -LiteralPath $cfgFile } else { $null }
    }
    if (Want 'h4') {
      # H4 with a Codex connection (the helper copy in the test home, hooks off) and a script connection.
      $cfgBefore = if (Test-Path -LiteralPath $cfgFile) { Get-Content -Raw -LiteralPath $cfgFile } else { $null }
      $codexJob = $null
      $hold = {
        param($port, $mbHome)
        $copy = Join-Path $mbHome "bin\mcp-headers-codex-$port.exe"
        New-Item -ItemType Directory -Force -Path (Split-Path $copy) | Out-Null
        Copy-Item -LiteralPath $mb -Destination $copy
        Add-Content -LiteralPath $cfgFile -Encoding utf8NoBOM -Value (@('[mcp_servers.membaton]', "url = ""http://127.0.0.1:$port/mcp""", ('http_headers_helper = ' + (Toml $copy)),
          'http_headers_helper_env_vars = ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY", "MEMBATON_TEST_HOME"]', 'default_tools_approval_mode = "approve"') -join "`n")
        $a = @('exec', '--skip-git-repo-check', '--ephemeral', '--json', '-s', 'workspace-write', '-C', (Join-Path $out 'work'), '-c', 'windows.sandbox="unelevated"',
          '-c', "model_reasoning_effort=""$Effort""", '-c', "model=""$Model""", '-c', 'features.hooks=false',
          'Harness test. 1) Call the membaton memory_recall tool once with query d0 and print its exact result or exact error. 2) Then run the shell command  Start-Sleep -Seconds 45  3) Reply DONE.')
        $script:codexJob = Start-ThreadJob -ScriptBlock { param($exe, $a, $o) & $exe @a > $o 2>&1 } -ArgumentList $codexExe, $a, (Join-Path $out 'h4-codex.jsonl')
        $ok = Wait-D0Client $port @('codex') 150
        if ($ok) { Start-Sleep 15 }
        [pscustomobject]@{ codex_connected = $ok; clients = (Get-D0Conns $port).clients }
      }
      try {
        $d0.h4 = Test-D0Handoff $out 'h4' $mb $hold
      } finally {
        if ($codexJob) { [void](Wait-Job $codexJob -Timeout 240); Stop-Job $codexJob -ErrorAction SilentlyContinue; Remove-Job $codexJob -Force -ErrorAction SilentlyContinue }
        if ($null -eq $cfgBefore) { Remove-Item -LiteralPath $cfgFile -ErrorAction SilentlyContinue } else { D0Write $cfgFile $cfgBefore }
      }
      $d0.h4_codex_tail = @(Get-Content -LiteralPath (Join-Path $out 'h4-codex.jsonl') -Tail 6 -ErrorAction SilentlyContinue)
    }
    if (-not $cfgExisted -and (Test-Path -LiteralPath $cfgFile)) { Remove-Item -LiteralPath $cfgFile }  # also drops the TUI's hook trust and sandbox choice
    $d0.cli = $cli
    D0Save $d0 (Join-Path $out 'd0-summary.json')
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
$hooks = LoadedHooks
@{ runs = $runs; helper_spawn_survived = $helperSpawnSurvived; foreign_hook_layers = $hooks.foreign } | ConvertTo-Json -Depth 6 | Set-Content -Encoding utf8NoBOM (Join-Path $out 'summary.json')
Write-Host "Config layers that define a hook: $($hooks.foreign.Count)"
Write-Host "Result folder: $out"
if ($hooks.foreign.Count) { throw "A config layer defines a hook that is not this run's own: see foreign_hook_layers in summary.json" }
