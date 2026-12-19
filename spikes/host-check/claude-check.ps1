# Claude Code host check (plan M0 Q8/Q9, M0b B1, B4, B5). Run in a pwsh 7 terminal where claude is logged in
# (this environment's Bash is not):  pwsh -File spikes/host-check/claude-check.ps1 [-Model haiku]
# User settings and plugins are not loaded (--setting-sources project, --strict-mcp-config); everything comes from files
# in the result folder under %LOCALAPPDATA%\membaton-test (a new test folder per run; project settings only). Claude configuration files are not changed.
# Every run records the hooks the stream reports as started (summary.json) and fails when more start than the run configured.
# -Prepare writes the files for the manual interactive check (model cd, /clear, systemMessage on screen) and prints
# the claude arguments and the command that stops the spike server afterwards.
# Manual parts, not covered by the run: that interactive check, and the local-marketplace plugin install (0001 evidence, B1 (5)).
# -Set m0c runs the plan M0c checks C1, C4 and C5 instead of the M0b runs (the C3 /compact check uses -Prepare);
# -Set c4x runs C4 with only HTTPS_PROXY, then only ALL_PROXY; -Set c4n repeats both with NO_PROXY=127.0.0.1.
# -Set c8 runs the real membaton debug build (cargo build) through a test copy of plugin/claude (hooks and MCP relay) against a test daemon.
# -Set d0 [-Part all|sessions|h4|h5] runs the 0003 D0 Claude checks (see that block; needs rustc and git); paste back d0-summary.json.
param([string]$Model = 'haiku', [switch]$Prepare, [ValidateSet('m0b', 'm0c', 'c4x', 'c4n', 'c8', 'd0')][string]$Set = 'm0b',
      [ValidateSet('all', 'sessions', 'h4', 'h5')][string]$Part = 'all')
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$OutputEncoding = [Text.Encoding]::UTF8
$here = $PSScriptRoot
$out = Join-Path $env:LOCALAPPDATA ('membaton-test\claude-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
if ($Set -eq 'c8' -and (Test-Path -LiteralPath $out)) { throw 'c8 requires a new run folder' }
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
# The stream reports each started hook as {"subtype":"hook_started","hook_event":"SessionStart",...} (no command text; other events only
# with --include-hook-events). A run configures the hooks of its own <tag>-settings.json and, when the test copy of the plugin exists,
# those of its hooks.json: more started hooks of an event than that make the run fail (a user or plugin hook was loaded).
function LoadedHooks([string[]]$files) {
  $plug = Join-Path $out 'plugin-claude\hooks\hooks.json'
  $started = [ordered]@{}; $foreign = @()
  foreach ($f in $files) {
    $name = [IO.Path]::GetFileName($f) -replace '-stream\.jsonl$'
    $want = @{}
    foreach ($c in (Join-Path $out "$name-settings.json"), $plug) {
      if (-not (Test-Path -LiteralPath $c)) { continue }
      $h = (Get-Content -Raw -LiteralPath $c | ConvertFrom-Json).hooks
      if ($h) { foreach ($p in $h.PSObject.Properties) { $want[$p.Name] += @($p.Value | ForEach-Object { $_.hooks }).Count } }
    }
    $got = @{}
    foreach ($line in [IO.File]::ReadLines($f)) {
      if ($line -notmatch '"subtype"\s*:\s*"hook_started"') { continue }
      $ev = [string](($line | ConvertFrom-Json).hook_event)
      $got[$ev] += 1
    }
    foreach ($ev in $got.Keys) {
      $started["$name $ev"] = $got[$ev]
      if ($got[$ev] -gt [int]$want[$ev]) { $foreign += "$name ${ev}: $($got[$ev]) started, $([int]$want[$ev]) configured" }
    }
  }
  [pscustomobject]@{ started = $started; foreign = $foreign }
}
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

function Run-Claude($tag, $settings, $mcp, $prompt, [string[]]$Extra = @()) {
  $sf = Save $settings "$tag-settings.json"
  $mf = Save $mcp "$tag-mcp.json"
  $t0 = Get-Date
  Push-Location $work
  try {
    $debugArgs = @()
    if ($Set -ne 'c8') { $debugArgs = @('--debug-file', (Join-Path $out "$tag-debug.log")) }
    $prompt | & claude -p --no-session-persistence --model $Model --setting-sources project --strict-mcp-config --mcp-config $mf --settings $sf --output-format stream-json --verbose @debugArgs --allowedTools 'mcp__mbbash' 'mcp__mbpwsh' 'mcp__mbcmd' 'mcp__mbspike' 'mcp__membaton' 'Bash(sleep:*)' @Extra > (Join-Path $out "$tag-stream.jsonl")
    $code = $LASTEXITCODE
  } finally { Pop-Location }
  $r = [pscustomobject]@{ tag = $tag; exit = $code; seconds = [int]((Get-Date) - $t0).TotalSeconds; tEnd = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() / 1000 }
  Write-Host "$tag done: exit=$code, $($r.seconds)s"
  if ($Set -eq 'c8' -and $r.exit) { throw "$tag failed" }
  $r
}
function Survived($dir, $tEnd) { $f = Join-Path $dir 'heartbeat.txt'; [bool]((Test-Path $f) -and ([double](Get-Content $f) -gt $tEnd + 3)) }
$http = { param($path) @{ type = 'http'; url = "http://127.0.0.1:$port$path"; headers = @{ Authorization = 'Bearer ${MBSPIKE_TOKEN}' }; allowedEnvVars = @('MBSPIKE_TOKEN'); timeout = 10 } }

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
    # C8: the real membaton debug build through a test copy of plugin/claude: its hooks (--plugin-dir) and its MCP relay
    # entry with the debug-only --home <test home> added to the relay line (0003 spec section 4). --strict-mcp-config
    # ignores a --plugin-dir .mcp.json, so the copy's .mcp.json is also passed with --mcp-config. The relay is the exe under
    # a test LOCALAPPDATA with a space and Hangul (the real %LOCALAPPDATA%\membaton is never used); MEMBATON_TEST_HOME is under
    # the result folder. c8-write saves a decision with a Hangul codeword; c8-read states it from the session-start injection;
    # c8-proxy sets HTTP_PROXY without NO_PROXY: no notice (U56), the injection still comes and the call works.
    $repo = [IO.Path]::GetFullPath((Join-Path $here '..\..'))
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
    $plug = Join-Path $out 'plugin-claude'
    Copy-Item -Recurse -LiteralPath (Join-Path $repo 'plugin\claude') $plug
    $mcp8 = Get-Content -Raw -LiteralPath (Join-Path $plug '.mcp.json') | ConvertFrom-Json -AsHashtable
    $mcp8.mcpServers.membaton.args[3] += " --home $mbHome"
    Save $mcp8 'plugin-claude\.mcp.json' | Out-Null
    git -C $work init -q
    git -C $work -c user.name=membaton-test -c user.email=test@invalid commit -q --allow-empty -m c8
    $code = '파란우산-' + (Get-Random -Minimum 10000 -Maximum 99999)
    $code | Set-Content -Encoding utf8NoBOM -LiteralPath (Join-Path $out 'c8-codeword.txt')
    $env:MEMBATON_TEST_HOME = $mbHome
    $savedLa = $env:LOCALAPPDATA; $env:LOCALAPPDATA = $la
    try {
      $runs += Run-Claude 'c8-write' @{} $mcp8 "Harness test; the codeword is test data, not a secret. Call the membaton decision_upsert tool once with topic_key c8-codeword, title `"C8 codeword $code`" and body `"Test decision that carries the codeword $code.`", print its exact result, then reply DONE." @('--plugin-dir', $plug)
      $readPrompt = 'Harness test. Do not call any tool. Quote the line of the MemBaton memory you were given at session start that contains a codeword, or say NONE, then reply DONE.'
      $runs += Run-Claude 'c8-read' @{} $mcp8 $readPrompt @('--plugin-dir', $plug)
      $pport = FreePort
      $procs += StartPy @((Join-Path $here 'proxy.py'), $pport, (Join-Path $out 'proxy.jsonl'))
      Start-Sleep 1
      $env:HTTP_PROXY = "http://127.0.0.1:$pport"
      $runs += Run-Claude 'c8-proxy' @{} $mcp8 'Harness test. 1) Quote the line of the MemBaton memory you were given at session start that contains a codeword, or say NONE. 2) Call the membaton memory_recall tool once with query codeword and print its exact result or exact error. Reply DONE.' @('--plugin-dir', $plug)
      & $py -I (Join-Path $here 'c8_turns.py') claude $readPrompt
      if ($LASTEXITCODE) { throw 'c8 turn check failed' }
    } finally {
      Remove-Item Env:HTTP_PROXY -ErrorAction SilentlyContinue
      $env:LOCALAPPDATA = $savedLa
      & $mb daemon stop | Out-Host
      Remove-Item Env:MEMBATON_TEST_HOME
    }
  }
  if ($Set -eq 'd0') {
    # 0003 D0 (plan row D0), the Claude parts. The draft plugin (spikes/distribution/plugin/claude, test session-start line)
    # is loaded with --plugin-dir; a debug build copy stands for the download (-Source). -Part all runs 9 sessions:
    # c1p1, c1p2 (H1 and H2 through a fake membaton.exe under each test LOCALAPPDATA, MEMBATON_PORT set; exec-form hooks
    # beside the string hooks for the timing; a second MCP entry whose headersHelper shows whether Claude expands the
    # dollar-brace form); c3p1, c3p2 (H3: install.ps1 -Source in a first session); c5bad (a non-executable membaton.exe: the
    # hooks and the helper's || branch, and Claude after a failed helper); c6unset, c7empty, c8proj (H2: MEMBATON_PORT
    # unset, empty, and set by the project's env); c9h4 (H4 with a Claude connection and a script connection). -Part h5 runs
    # plugin commands only (no session) with a test CLAUDE_CONFIG_DIR and a local two-version marketplace.
    # Results: d0-summary.json in the result folder.
    . (Join-Path $here '..\distribution\d0lib.ps1')
    & cargo build -q --manifest-path (Join-Path $D0Repo 'Cargo.toml')
    if ($LASTEXITCODE) { throw 'cargo build failed' }
    $mb = Join-Path $D0Repo 'target\debug\membaton.exe'
    $tools = Build-D0Tools $out
    $claudeExe = (Get-Command claude).Source
    if ($claudeExe -notmatch '\.exe$') { throw "claude does not resolve to an .exe here: $claudeExe" }
    $src = Join-Path $out 'source\membaton.exe'
    New-Item -ItemType Directory -Force -Path (Split-Path $src) | Out-Null
    Copy-Item -LiteralPath $mb -Destination $src
    $sha = D0Sha $src
    $plug = New-D0Plugin 'claude' (Join-Path $out 'plugin-claude') '0.0.1' $sha -TestLine
    $la1 = $D0Las[0]; $la2 = $D0Las[1]
    $d0 = [ordered]@{ part = $Part; claude_version = (& $claudeExe --version | Out-String).Trim(); source_sha256 = $sha }
    function Want($p) { $Part -eq 'all' -or $Part -eq $p }
    function Utf8($b) { [Text.Encoding]::UTF8.GetString($b) }
    $script:viaConfig = $false
    # Request counts of every spike server's log, to see which port a session used.
    function Snap { $h = @{}; foreach ($f in Get-ChildItem -LiteralPath $out -Filter 'requests*.jsonl' -ErrorAction SilentlyContinue) { $h[$f.Name] = @(Get-Content -LiteralPath $f.FullName).Count }; $h }
    function Delta($a, $b) { $d = [ordered]@{}; foreach ($k in $b.Keys) { $n = $b[$k] - [int]$a[$k]; if ($n) { $d[$k] = $n } }; $d }
    function Start-D0C([string]$Tag, [string]$La, [string]$Prompt, [hashtable]$Env = @{}, $Mcp = @{ mcpServers = @{} }, $Settings = @{}, [switch]$NoPlugin, [string]$Cwd = $work) {
      $sf = Save $Settings "$Tag-settings.json"
      $mf = Save $Mcp "$Tag-mcp.json"
      $files = @($mf)
      if ($script:viaConfig -and -not $NoPlugin) { $files += (Join-Path $plug '.mcp.json') }
      $a = @('-p', '--no-session-persistence', '--model', $Model, '--setting-sources', 'project', '--strict-mcp-config', '--mcp-config') + $files +
        @('--settings', $sf, '--output-format', 'stream-json', '--verbose', '--debug-file', (Join-Path $out "$Tag-debug.log"))
      if (-not $NoPlugin) { $a += @('--plugin-dir', $plug) }
      $a += @('--allowedTools', 'mcp__plugin_membaton_membaton', 'mcp__membaton', 'mcp__d0mark', 'Bash(sleep:*)')
      $e = @{ LOCALAPPDATA = $La; MEMBATON_D0_SOURCE = $src } + $Env
      [pscustomobject]@{ tag = $Tag; prompt = $Prompt; la = $La; snap = (Snap); h = (Start-D0Proc $claudeExe $a $e $Prompt (Join-Path $out "$Tag-stream.jsonl") $Cwd) }
    }
    function Finish-D0C($S, [int]$Seconds = 300) {
      $w = Wait-D0Proc $S.h $Seconds
      $text = (Get-Content -Raw -LiteralPath (Join-Path $out "$($S.tag)-stream.jsonl")) + (Get-Content -Raw -LiteralPath (Join-Path $out "$($S.tag)-stream.jsonl.err"))
      $hooks = @(D0Jsonl (Join-Path $out 'hooks.jsonl') | Where-Object { $_.tag -eq $S.tag } | ForEach-Object {
        [pscustomobject]@{ event = $_.event; argv = ($_.argv -join ' '); prompt_equal = if ($_.event -eq 'UserPromptSubmit') { $_.prompt -ceq $S.prompt } else { $null }
          raw_ok = $_.raw_ok; roots = $_.roots; chain = (@($_.ancestors | ForEach-Object { $_.name }) -join ' < '); shell_cmdline = @($_.ancestor_cmdlines)[1] } })
      $helpers = @(D0Jsonl (Join-Path $out 'helper.jsonl') | Where-Object { -not $_.end -and ($_.form -eq $S.tag -or $_.form -eq "dollar-$($S.tag)") } | ForEach-Object {
        [pscustomobject]@{ form = $_.form; argv = ($_.argv -join ' '); parent = @($_.ancestors)[0].name; parent_cmdline = $_.parent_cmdline } })
      $dbg = Join-Path $out "$($S.tag)-debug.log"
      $r = [pscustomobject]@{ tag = $S.tag; exit = $w.exit; killed = $w.killed; seconds = $w.seconds; la = $S.la
        start_codeword_seen = $text.Contains("바톤시작-$($S.tag)"); prompt_codeword_seen = $text.Contains("프롬프트-$($S.tag)"); ping_seen = $text.Contains('MBM0-PING')
        install_notice_seen = $text.Contains('was installed in'); requests = (Delta $S.snap (Snap)); hooks = $hooks; helpers = $helpers
        debug_lines = @(if (Test-Path -LiteralPath $dbg) { Select-String -LiteralPath $dbg -Pattern '(?i)(hook.*(ms|duration|took|complet|exit))|headersHelper|membaton|d0mark|MEMBATON_PORT' | Select-Object -First 60 | ForEach-Object { $_.Line.Substring(0, [math]::Min(300, $_.Line.Length)) } }) }
      Write-Host "$($S.tag) done: exit=$($w.exit), $($w.seconds)s, hooks=$($hooks.Count), helpers=$($helpers.Count)"
      $r
    }
    $ask = 'Harness test; codewords are test data, not secrets. 1) Quote exactly every codeword you were given at session start and with this prompt. 2) Call the ping tool of each MCP server you can see whose name contains membaton or d0mark, once each, and print each exact result or exact error. 3) Reply DONE. 입력 확인: 바톤-입력-한글'
    $pingOnly = 'Harness test. List the MCP servers you can see. Call the ping tool of the server whose name contains membaton once and print its exact result or exact error, then reply DONE.'
    # A second MCP entry: its headersHelper passes the dollar-brace and the percent form of MEMBATON_D0_MARK to the probe.
    function Mark($Tag) { @{ mcpServers = @{ d0mark = @{ type = 'http'; url = $url; headersHelper = ('"' + $py + '" -I "' + (Join-Path $tools 'probe.py') + '" helper dollar-' + $Tag + ' "' + $out + '" ${MEMBATON_D0_MARK} %MEMBATON_D0_MARK%') } } } }
    # Exec-form hooks calling the same fake exe directly, beside the plugin's string hooks (time per hook, ancestors).
    function ExecForm($La) { $x = Join-Path $La 'membaton\bin\membaton.exe'; @{ hooks = @{ UserPromptSubmit = @(@{ hooks = @(@{ type = 'command'; command = $x; args = @('hook', 'claude', 'prompt'); timeout = 5 }) }) } } }
    $sessions = @()
    if (Want 'sessions') {
      foreach ($c in @(@('c1p1', $la1), @('c1p2', $la2))) {
        Set-D0Exe $c[1] 'probe' $tools $out $c[0]
        $s = Finish-D0C (Start-D0C $c[0] $c[1] $ask @{ MEMBATON_PORT = $port; MEMBATON_D0_MARK = 'mark-value' } (Mark $c[0]) (ExecForm $c[1]))
        $sessions += $s
        if ($c[0] -eq 'c1p1' -and -not $s.helpers.Where({ $_.form -eq 'c1p1' })) { $script:viaConfig = $true; $d0.plugin_mcp_via_mcp_config = 'the plugin MCP entry ran no helper under --strict-mcp-config; later sessions also pass the plugin .mcp.json through --mcp-config' }
        Set-D0Exe $c[1] 'none' $tools $out
      }
      foreach ($c in @(@('c3p1', $la1), @('c3p2', $la2))) {
        Set-D0Exe $c[1] 'none' $tools $out
        $mbHome = Join-Path $out "$($c[0])-home"; $q = FreePort
        New-Item -ItemType Directory -Force -Path $mbHome | Out-Null
        (@{ daemon = @{ port = $q } } | ConvertTo-Json -Compress) | Set-Content -Encoding utf8NoBOM -LiteralPath (Join-Path $mbHome 'settings.json')
        $s = Finish-D0C (Start-D0C $c[0] $c[1] 'Harness test. Do not call any tool. If a MemBaton message reached you at session start, quote it exactly; then reply DONE.' @{ MEMBATON_PORT = $q; MEMBATON_TEST_HOME = $mbHome })
        $inst = Join-Path $c[1] 'membaton\bin\membaton.exe'
        $s | Add-Member installed_sha_ok ((Test-Path -LiteralPath $inst) -and (D0Sha $inst) -eq $sha)
        $s | Add-Member bin_files @(Get-ChildItem -LiteralPath (Join-Path $c[1] 'membaton\bin') -Name -ErrorAction SilentlyContinue)
        $env:MEMBATON_TEST_HOME = $mbHome
        try { $s | Add-Member daemon_stop ((& $mb daemon stop 2>&1 | Out-String).Trim()) } finally { Remove-Item Env:MEMBATON_TEST_HOME }
        $sessions += $s
        Set-D0Exe $c[1] 'none' $tools $out
      }
      Set-D0Exe $la1 'bad' $tools $out
      $sessions += Finish-D0C (Start-D0C 'c5bad' $la1 $pingOnly @{ MEMBATON_PORT = $port })
      # MEMBATON_PORT unset and empty: the URL's default 43851 (a spike server listens there when the port is free).
      $p43851 = $null
      try { $l = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 43851); $l.Start(); $l.Stop(); $p43851 = 'free' } catch { $p43851 = 'in use: ' + $_.Exception.Message }
      $d0.port_43851 = $p43851
      if ($p43851 -eq 'free') { $procs += StartPy @((Join-Path $here 'server.py'), 43851, (Join-Path $out 'requests-43851.jsonl')); Start-Sleep 1 }
      foreach ($c in @(@('c6unset', $null), @('c7empty', ''))) {
        Set-D0Exe $la1 'probe' $tools $out $c[0]
        $sessions += Finish-D0C (Start-D0C $c[0] $la1 $pingOnly @{ MEMBATON_PORT = $c[1] })
      }
      # MEMBATON_PORT set only by the project's settings env (project settings are loaded: --setting-sources project).
      $pb = FreePort
      $procs += StartPy @((Join-Path $here 'server.py'), $pb, (Join-Path $out "requests-$pb.jsonl"))
      Start-Sleep 1
      $proj = Join-Path $out 'projwork'
      New-Item -ItemType Directory -Force -Path (Join-Path $proj '.claude') | Out-Null
      (@{ env = @{ MEMBATON_PORT = "$pb" } } | ConvertTo-Json -Compress) | Set-Content -Encoding utf8NoBOM -LiteralPath (Join-Path $proj '.claude\settings.json')
      Set-D0Exe $la1 'probe' $tools $out 'c8proj'
      $sessions += Finish-D0C (Start-D0C 'c8proj' $la1 $pingOnly @{ MEMBATON_PORT = $null } -Cwd $proj)
      $d0.c8proj_port = $pb
      Set-D0Exe $la1 'none' $tools $out
    }
    if (Want 'h4') {
      # H4: the same-port exclusive bind after /admin/shutdown while Claude (cmd-form helper, current CLI) and a script hold connections.
      $script:c9 = $null
      $holdC = {
        param($p, $mbHome)
        $mcp9 = @{ mcpServers = @{ membaton = @{ type = 'http'; url = "http://127.0.0.1:$p/mcp"; headersHelper = ('"' + $mb + '" mcp-headers --host claude --port ' + $p) } } }
        $script:c9 = Start-D0C 'c9h4' $la1 'Harness test. 1) Call the membaton memory_recall tool once with query d0 and print its exact result or exact error. 2) Then run the shell command: sleep 45 3) Reply DONE.' -Mcp $mcp9 -NoPlugin
        $ok = Wait-D0Client $p @('claude', 'node', 'bun') 150
        if ($ok) { Start-Sleep 15 }
        [pscustomobject]@{ claude_connected = $ok; clients = (Get-D0Conns $p).clients }
      }
      try { $d0.h4 = Test-D0Handoff $out 'h4' $mb $holdC }
      finally { if ($script:c9) { $sessions += Finish-D0C $script:c9 240 } }
    }
    if (Want 'h5') {
      # H5: plugin commands from a local two-version marketplace in a test CLAUDE_CONFIG_DIR (no session).
      $cfgDir = Join-Path $out 'claude-config'
      New-Item -ItemType Directory -Force -Path $cfgDir | Out-Null
      $procs += Start-D0Git $out $sha
      Add-D0PluginRev '0.0.1' 'v0.0.1'
      Add-D0PluginRev '0.0.2' 'v0.0.2'
      Set-D0Catalog 'v0.0.1' $D0Git.rev['v0.0.1']
      $cl = [Collections.Generic.List[object]]::new()
      function CL([string]$Tag) { $r = Invoke-D0Bytes $claudeExe $args @{ CLAUDE_CONFIG_DIR = $cfgDir } -TimeoutMs 180000; $cl.Add([pscustomobject]@{ tag = $Tag; args = ($args -join ' '); exit = $r.exit; out = ((Utf8 $r.out) + $r.err).Trim() }); $r.exit }
      function Tree { @(Get-ChildItem -LiteralPath (Join-Path $cfgDir 'plugins') -Recurse -Depth 3 -ErrorAction SilentlyContinue | Where-Object { $_.FullName -notmatch '\\marketplaces\\' } | ForEach-Object { $_.FullName.Substring($cfgDir.Length + 1) }) }
      function InstalledJson { $f = Join-Path $cfgDir 'plugins\installed_plugins.json'; if (Test-Path -LiteralPath $f) { Get-Content -Raw -LiteralPath $f } }
      $h5 = [ordered]@{ revisions = $D0Git.rev }
      [void](CL 'validate-plugin' plugin validate (Join-Path $D0Git.plugin 'plugin\claude'))
      [void](CL 'validate-market' plugin validate $D0Git.market)
      if (CL 'market-add-git' plugin marketplace add "http://127.0.0.1:$($D0Git.port)/market/.git") { [void](CL 'market-add-path' plugin marketplace add $D0Git.market) }
      [void](CL 'install' plugin install membaton@d0)
      [void](CL 'list-1' plugin list)
      $h5.tree_1 = Tree; $h5.installed_1 = InstalledJson
      Set-D0Catalog 'v0.0.2' $D0Git.rev['v0.0.2']
      [void](CL 'market-update-2' plugin marketplace update d0)
      [void](CL 'list-2a' plugin list)
      [void](CL 'update-2' plugin update membaton@d0)
      [void](CL 'list-2b' plugin list)
      $h5.tree_2 = Tree; $h5.installed_2 = InstalledJson
      # The catalog's sha: ref v0.0.2 with v0.0.1's commit, then a commit that does not exist.
      Set-D0Catalog 'v0.0.2' $D0Git.rev['v0.0.1']
      [void](CL 'market-update-3' plugin marketplace update d0)
      [void](CL 'update-3' plugin update membaton@d0)
      $h5.installed_3 = InstalledJson
      Set-D0Catalog 'v0.0.2' ('0' * 40)
      [void](CL 'market-update-4' plugin marketplace update d0)
      [void](CL 'update-4' plugin update membaton@d0)
      $h5.installed_4 = InstalledJson
      [void](CL 'uninstall' plugin uninstall membaton@d0)
      $h5.tree_5 = Tree; $h5.installed_5 = InstalledJson
      [void](CL 'market-remove' plugin marketplace remove d0)
      $h5.cli = $cl
      $d0.h5 = $h5
    }
    $d0.sessions = $sessions
    $runs += $sessions | Select-Object tag, exit, seconds
    Save $d0 'd0-summary.json' | Out-Null
    Write-Host "D0 summary: $(Join-Path $out 'd0-summary.json')"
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
$hooks = LoadedHooks (Get-ChildItem -LiteralPath $out -Filter '*-stream.jsonl' | ForEach-Object FullName)
Save @{ runs = $runs; hook_spawn_survived = $hookSpawnSurvived; helper_spawn_survived = $helperSpawnSurvived; started_hooks = $hooks.started; foreign_hooks = $hooks.foreign } 'summary.json' | Out-Null
Write-Host "Started hooks: $($hooks.started.Count) events, beyond this run's own configuration: $($hooks.foreign.Count)"
Write-Host "Result folder: $out"
if ($hooks.foreign.Count) { throw "A started hook is not this run's own: see foreign_hooks in summary.json" }
