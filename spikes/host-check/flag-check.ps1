# 0013 spike: Codex's under-development feature mcp_2026_07_28 against MemBaton's relay (debug build, test daemon) and a
# 2025-only stdio MCP server (mcp2025.py). Both servers run behind relaylog.py / their own log, so the logs hold what each
# server received (methods, protocol versions, _meta keys, tool names; no content). Runs: off (default), on-enable
# (--enable), on-config (-c features.mcp_2026_07_28=true), on-file (config.toml written by codex features enable).
# The test CODEX_HOME must carry .membaton-test-home and no config.toml; it ends without one. Run from a job that allows breakaway (as h11).
# -Extra instead runs off-disable (--disable, the same two servers) and http-off / http-on: server.py (a 2025-only Streamable
# HTTP server; server/discover gets -32601) as a url server, the flag off, then on.
# -Matrix instead runs mcp_2026_07_28 x mcp_connection_sharing (both servers), sharing off + flag on with the per-server
# CODEX_MCP_PROTOCOL_VERSION=2026-07-28 env, then two default runs that call memory_recall twice around a 30 s sleep: the
# test daemon restarted between the calls (restart-daemon), and the relay process tree killed between them (kill-relay), then
# s0-file (mcp_connection_sharing off in the test config.toml by codex features disable) and s1-enable (codex features enable
# mcp_connection_sharing, a new session); each -Matrix run records the test database's mcp_era_* values after it (0013 spec 6).
# The default set and -Matrix end by printing the test home's membaton doctor mcp lines.
# Usage: pwsh -File spikes/host-check/flag-check.ps1 [-CodexHome <dir>] [-Extra | -Matrix]
param([string]$CodexHome = (Join-Path $env:LOCALAPPDATA 'membaton-test\codex-home'), [string]$Effort = 'low', [string]$Model = 'gpt-6-luna', [switch]$Extra, [switch]$Matrix)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$OutputEncoding = [Text.Encoding]::UTF8
$CodexHome = [IO.Path]::GetFullPath($CodexHome).TrimEnd('\')
$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..')).TrimEnd('\')
if (-not (Test-Path -LiteralPath (Join-Path $CodexHome '.membaton-test-home'))) { throw "Not a marked test home: $CodexHome" }
if ($CodexHome.StartsWith($repo, [StringComparison]::OrdinalIgnoreCase)) { throw 'The test home must be outside the repository' }
$cfgFile = Join-Path $CodexHome 'config.toml'
if (Test-Path -LiteralPath $cfgFile) { throw "config.toml already exists in the test home: $cfgFile" }
$here = $PSScriptRoot
$py = (Get-Command python).Source
$out = Join-Path $env:LOCALAPPDATA ('membaton-test\flag-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
$work = Join-Path $out 'work'
New-Item -ItemType Directory -Force $work | Out-Null
$env:CODEX_HOME = $CodexHome
function FreePort { $l = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0); $l.Start(); $p = $l.LocalEndpoint.Port; $l.Stop(); $p }
function Toml($s) { '"' + $s.Replace('\', '\\').Replace('"', '\"') + '"' }
function TArr([string[]]$a) { '[' + (($a | ForEach-Object { Toml $_ }) -join ', ') + ']' }

& cargo build -q --manifest-path (Join-Path $repo 'Cargo.toml')
if ($LASTEXITCODE) { throw 'cargo build failed' }
$mb = Join-Path $repo 'target\debug\membaton.exe'
# The test home's doctor mcp lines (0013 spec 5); CLAUDE_CONFIG_DIR names a missing test folder, so doctor reads no Claude home.
function DoctorMcp {
  $saved = $env:CLAUDE_CONFIG_DIR; $env:CLAUDE_CONFIG_DIR = Join-Path $out 'no-claude-config'
  try { @(& $mb doctor 2>&1 | ForEach-Object { "$_" } | Where-Object { $_ -match '^\[\w+\] mcp: ' }) } finally { $env:CLAUDE_CONFIG_DIR = $saved }
}
function Era { (& $py -I (Join-Path $here 'flag_query.py') (Join-Path $mbHome 'membaton.db') | ConvertFrom-Json).mcp_era }
function Snap($r) { $r.era = Era; Write-Host "  era: $($r.era | ConvertTo-Json -Compress)"; $r }
$mbHome = Join-Path $out 'mbhome'
New-Item -ItemType Directory -Force $mbHome | Out-Null
$sport = FreePort
@{ daemon = @{ port = (FreePort) }; summarizer = @{ backends = @('anthropic'); idle_minutes = 1 } } | ConvertTo-Json -Depth 4 -Compress |
  Set-Content -Encoding utf8NoBOM -LiteralPath (Join-Path $mbHome 'settings.json')
'ANTHROPIC_API_KEY=flag-stub-placeholder' | Set-Content -Encoding utf8NoBOM -LiteralPath (Join-Path $mbHome '.env')  # not a key: the stub ignores it
'flag' | Set-Content -Encoding utf8NoBOM -LiteralPath (Join-Path $work 'notes.txt')
git -C $work init -q
git -C $work add notes.txt
git -C $work -c user.name=membaton-test -c user.email=test@invalid commit -q -m flag
function MbHook($ev, $name, $t) { "hooks.$ev=[{hooks=[{type=`"command`",command=$(Toml "$mb hook codex $name"),commandWindows=$(Toml "& '$mb' hook codex $name"),timeout=$t}]}]" }
$hooks = @((MbHook 'SessionStart' 'session-start' 10), (MbHook 'UserPromptSubmit' 'prompt' 5), (MbHook 'Stop' 'stop' 5))
$prompt = 'Harness test. 1) Call the membaton memory_recall tool once with query flagcheck; report only whether it returned an error (yes or no) and how many items it returned. 2) Call the old2025 ping2025 tool once and print its exact result or exact error. Reply DONE.'
function Servers($tag) {
  @("mcp_servers.membaton.command=$(Toml $py)",
    "mcp_servers.membaton.args=$(TArr @('-I', (Join-Path $here 'relaylog.py'), (Join-Path $out "$tag-relay.jsonl"), $mb, 'mcp-relay', '--host', 'codex', '--home', $mbHome))",
    'mcp_servers.membaton.default_tools_approval_mode="approve"',
    "mcp_servers.old2025.command=$(Toml $py)",
    "mcp_servers.old2025.args=$(TArr @('-I', (Join-Path $here 'mcp2025.py'), (Join-Path $out "$tag-old2025.jsonl")))",
    'mcp_servers.old2025.default_tools_approval_mode="approve"')
}
function CodexArgs($tag, [string[]]$extra) {
  $a = @('exec') + $extra + @('--dangerously-bypass-hook-trust', '--skip-git-repo-check', '--ephemeral', '--json', '-C', $work, '-c', 'sandbox_mode="workspace-write"',
    '-c', 'windows.sandbox="unelevated"', '-c', "model_reasoning_effort=`"$Effort`"", '-c', "model=`"$Model`"")
  foreach ($c in $hooks + (Servers $tag)) { $a += @('-c', $c) }
  $a
}
function Summ($tag, $exit, $t0) {
  $ev = @(Get-Content -LiteralPath (Join-Path $out "$tag.jsonl") | ForEach-Object { try { $_ | ConvertFrom-Json } catch {} })
  $tid = ($ev | Where-Object { $_.type -eq 'thread.started' } | Select-Object -First 1).thread_id
  $calls = @($ev | Where-Object { $_.type -eq 'item.completed' -and $_.item.type -eq 'mcp_tool_call' } | ForEach-Object { [ordered]@{ server = $_.item.server; tool = $_.item.tool; status = $_.item.status; error = [bool]$_.item.error; error_message = if ($_.item.error) { "$($_.item.error.message)".Substring(0, [Math]::Min(300, "$($_.item.error.message)".Length)) } } })
  $r = [ordered]@{ tag = $tag; exit = $exit; seconds = [int]((Get-Date) - $t0).TotalSeconds; thread = $tid; mcp_calls = $calls }
  Write-Host "$tag done: exit=$exit, $($r.seconds)s, thread $tid, calls $($calls.Count)"
  $r
}
# Starts codex in a thread job; waits for the relay's first tools/call answer, runs $mid, then waits for the run.
function RunMid($tag, [string[]]$extra, $p, [scriptblock]$mid) {
  $a = CodexArgs $tag $extra
  $t0 = Get-Date
  $job = Start-ThreadJob -ScriptBlock { param($a, $p, $o, $e) & codex @a $p > $o 2> $e; $LASTEXITCODE } -ArgumentList $a, $p, (Join-Path $out "$tag.jsonl"), (Join-Path $out "$tag.err")
  $log = Join-Path $out "$tag-relay.jsonl"
  $until = (Get-Date).AddSeconds(180)
  do { Start-Sleep 1; $seen = (Test-Path -LiteralPath $log) -and (Select-String -LiteralPath $log -Pattern '"dir": "out", "id": \d+, "result_keys": \["content"' -Quiet) } while (-not $seen -and (Get-Date) -lt $until)
  $midOut = if ($seen) { & $mid } else { 'first call not seen' }
  $exit = Receive-Job (Wait-Job $job -Timeout 300) ; Remove-Job $job -Force
  $r = Summ $tag $exit $t0
  $r.mid = $midOut
  $r
}
function RunFlag($tag, [string[]]$extra) {
  $a = CodexArgs $tag $extra
  $t0 = Get-Date
  & codex @a $prompt > (Join-Path $out "$tag.jsonl") 2> (Join-Path $out "$tag.err")
  Summ $tag $LASTEXITCODE $t0
}
$f = [ordered]@{ codex_home = $CodexHome; out = $out }
$env:MEMBATON_TEST_HOME = $mbHome
& $mb ensure | Out-Null  # creates the token file; stopped at once
& $mb daemon stop | Out-Null
$stub = Start-Process $py -ArgumentList @('-I', (Join-Path $here 'sumstub.py'), $sport, (Join-Path $out 'stub.jsonl')) -PassThru -WindowStyle Hidden
$env:MEMBATON_TEST_SUMMARIZER_URL = "http://127.0.0.1:$sport"
$daemon = Start-Process $mb -ArgumentList @('daemon', 'run', '--home', $mbHome) -PassThru -WindowStyle Hidden
Remove-Item Env:MEMBATON_TEST_SUMMARIZER_URL
$runs = @()
try {
  $until = (Get-Date).AddSeconds(20)
  do { Start-Sleep 1; $st = (& $mb daemon status 2>&1 | Out-String).Trim() } while ($st -notmatch "pid=$($daemon.Id)\b" -and (Get-Date) -lt $until)
  if ($st -notmatch "pid=$($daemon.Id)\b") { throw "the test daemon did not start: $st" }
  $f.daemon_pid = $daemon.Id
  if ($Matrix) {
    $runs += Snap (RunFlag 'f0-s1' @())
    $runs += Snap (RunFlag 'f1-s1' @('--enable', 'mcp_2026_07_28'))
    $runs += Snap (RunFlag 'f0-s0' @('--disable', 'mcp_connection_sharing'))
    $runs += Snap (RunFlag 'f1-s0' @('--enable', 'mcp_2026_07_28', '--disable', 'mcp_connection_sharing'))
    $runs += Snap (RunFlag 'f1-s0-env' @('--enable', 'mcp_2026_07_28', '--disable', 'mcp_connection_sharing', '-c', 'mcp_servers.membaton.env={CODEX_MCP_PROTOCOL_VERSION="2026-07-28"}', '-c', 'mcp_servers.old2025.env={CODEX_MCP_PROTOCOL_VERSION="2026-07-28"}'))
    $twice = 'Harness test. 1) Call the membaton memory_recall tool once with query flagcheck; report only whether it returned an error. 2) Run the shell command  Start-Sleep -Seconds 30  3) Call the membaton memory_recall tool once more with query flagcheck; report whether it returned an error and print the exact error text if any. Reply DONE.'
    $runs += Snap (RunMid 'restart-daemon' @() $twice {
      $old = $script:daemon.Id
      $stopOut = (& $mb daemon stop 2>&1 | Out-String).Trim()
      [void]$script:daemon.WaitForExit(15000)
      $env:MEMBATON_TEST_SUMMARIZER_URL = "http://127.0.0.1:$sport"
      $script:daemon = Start-Process $mb -ArgumentList @('daemon', 'run', '--home', $mbHome) -PassThru -WindowStyle Hidden
      Remove-Item Env:MEMBATON_TEST_SUMMARIZER_URL
      $u = (Get-Date).AddSeconds(20)
      do { Start-Sleep 1; $s = (& $mb daemon status 2>&1 | Out-String).Trim() } while ($s -notmatch "pid=$($script:daemon.Id)\b" -and (Get-Date) -lt $u)
      [ordered]@{ old_pid = $old; stop = $stopOut; new_pid = $script:daemon.Id; new_up = $s -match "pid=$($script:daemon.Id)\b"; at = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() / 1000 }
    })
    $runs += Snap (RunMid 'kill-relay' @() $twice {
      $w = @(Get-CimInstance Win32_Process -Filter "Name = 'python.exe'" | Where-Object { $_.CommandLine -like '*kill-relay-relay.jsonl*' })
      foreach ($p in $w) { taskkill /T /F /PID $p.ProcessId 2>$null | Out-Null }
      [ordered]@{ killed_wrappers = $w.Count; at = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() / 1000 }
    })
    # The sharing re-enable run (0013 spec 6): sharing off in config.toml, then Codex's own enable command and a new session.
    $f.sharing_disable_output = @(& codex features disable mcp_connection_sharing 2>&1 | ForEach-Object { "$_" }); $f.sharing_disable_exit = $LASTEXITCODE
    $f.config_after_sharing_disable = Get-Content -Raw -LiteralPath $cfgFile -ErrorAction SilentlyContinue
    $runs += Snap (RunFlag 's0-file' @())
    $f.doctor_mcp_sharing_off = DoctorMcp
    $f.sharing_enable_output = @(& codex features enable mcp_connection_sharing 2>&1 | ForEach-Object { "$_" }); $f.sharing_enable_exit = $LASTEXITCODE
    $f.config_after_sharing_enable = Get-Content -Raw -LiteralPath $cfgFile -ErrorAction SilentlyContinue
    $runs += Snap (RunFlag 's1-enable' @())
    Remove-Item -LiteralPath $cfgFile
    $f.doctor_mcp = DoctorMcp
    $f.doctor_mcp | ForEach-Object { Write-Host $_ }
    $f.db = & $py -I (Join-Path $here 'flag_query.py') (Join-Path $mbHome 'membaton.db') | ConvertFrom-Json
    return
  }
  if ($Extra) {
    $runs += RunFlag 'off-disable' @('--disable', 'mcp_2026_07_28')
    $hport = FreePort
    $env:MBSPIKE_TOKEN = 'm0-spike-token'
    $srv = Start-Process $py -ArgumentList @('-I', (Join-Path $here 'server.py'), $hport, (Join-Path $out 'http-requests.jsonl')) -PassThru -WindowStyle Hidden
    Start-Sleep 1
    $prompt = 'Harness test. Call the mbspike ping tool once and print its exact result or exact error, then reply DONE.'
    function Servers($tag) { @("mcp_servers.mbspike.url=$(Toml "http://127.0.0.1:$hport/mcp")", 'mcp_servers.mbspike.bearer_token_env_var="MBSPIKE_TOKEN"', 'mcp_servers.mbspike.default_tools_approval_mode="approve"') }
    try {
      $runs += RunFlag 'http-off' @()
      $runs += RunFlag 'http-on' @('--enable', 'mcp_2026_07_28')
    } finally { taskkill /T /F /PID $srv.Id 2>$null | Out-Null }
    return
  }
  $f.features_list_before = @(& codex features list 2>&1 | ForEach-Object { "$_" })
  $runs += RunFlag 'off' @()
  $runs += RunFlag 'on-enable' @('--enable', 'mcp_2026_07_28')
  $runs += RunFlag 'on-config' @('-c', 'features.mcp_2026_07_28=true')
  $f.enable_output = @(& codex features enable mcp_2026_07_28 2>&1 | ForEach-Object { "$_" }); $f.enable_exit = $LASTEXITCODE
  $f.config_after_enable = Get-Content -Raw -LiteralPath $cfgFile -ErrorAction SilentlyContinue
  $f.features_list_after_enable = @(& codex features list 2>&1 | ForEach-Object { "$_" })
  $runs += RunFlag 'on-file' @()
  $f.disable_output = @(& codex features disable mcp_2026_07_28 2>&1 | ForEach-Object { "$_" }); $f.disable_exit = $LASTEXITCODE
  $f.config_after_disable = Get-Content -Raw -LiteralPath $cfgFile -ErrorAction SilentlyContinue
  $f.features_list_after_disable = @(& codex features list 2>&1 | ForEach-Object { "$_" })
  $f.enable_again_output = @(& codex features enable mcp_2026_07_28 2>&1 | ForEach-Object { "$_" })
  $f.config_after_enable_again = Get-Content -Raw -LiteralPath $cfgFile -ErrorAction SilentlyContinue
  $f.doctor_mcp = DoctorMcp
  $f.doctor_mcp | ForEach-Object { Write-Host $_ }
  $f.db = & $py -I (Join-Path $here 'flag_query.py') (Join-Path $mbHome 'membaton.db') | ConvertFrom-Json
} finally {
  if (Test-Path -LiteralPath $cfgFile) { Remove-Item -LiteralPath $cfgFile }
  & $mb daemon stop | Out-Host
  if (-not $daemon.WaitForExit(15000)) { taskkill /T /F /PID $daemon.Id 2>$null | Out-Null }
  taskkill /T /F /PID $stub.Id 2>$null | Out-Null
  Remove-Item Env:MEMBATON_TEST_HOME
  $f.runs = $runs
  $f | ConvertTo-Json -Depth 8 | Set-Content -Encoding utf8NoBOM -LiteralPath (Join-Path $out 'flag.json')
}
Write-Host "Result folder: $out"
