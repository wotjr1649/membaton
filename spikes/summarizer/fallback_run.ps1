# 0002 plan F5: a real fallback run and summarizer detect, from a normal (not elevated) pwsh with the debug build.
# Before: an elevated run made the codex auth.json link in fallback-home (no daemon, no call).
# 1. Settings: backends ["claude","codex"], cross_vendor, idle 1 minute, claude_path from PATH; .env with a made-up
#    CLAUDE_CODE_OAUTH_TOKEN, so claude is rejected (a setup error) and the same run falls back to codex.
# 2. summarizer test --backend codex (one counted call; records the link, fills summarizer.codex_path).
# 3. Hooks for one Claude session over a small transcript in a scratch git repository; waits up to 5 minutes.
# 4. Prints the summary_log rows, the next session-start answer (notices), a secret check and summarizer detect.
# No .env value of the user is read or printed; the token here is made up.
param([string]$Base = "$env:LOCALAPPDATA\membaton-test", [int]$Port = 47651)
$ErrorActionPreference = 'Stop'
# UTF-8 without a BOM: pwsh writes $OutputEncoding's preamble into a pipe to a native program, and hook input must be plain JSON
[Console]::OutputEncoding = [Text.Encoding]::UTF8; $OutputEncoding = [Text.UTF8Encoding]::new($false)
$exe = (Resolve-Path (Join-Path $PSScriptRoot '..\..\target\debug\membaton.exe')).Path
$h = Join-Path $Base 'fallback-home'
if (-not (Test-Path (Join-Path $h 'state\codex-home\auth.json'))) { throw "no codex link in $h; the elevated step must run first" }
$env:MEMBATON_TEST_HOME = $h
$lf = [string][char]10
$token = 'sk-ant-oat01-membaton-made-up-token-0000000000'
$claude = (Get-Command claude.exe -ErrorAction Stop).Source
$s = @{ daemon = @{ port = $Port }; summarizer = @{ backends = @('claude', 'codex'); cross_vendor = $true; idle_minutes = 1; claude_path = $claude } } | ConvertTo-Json -Depth 3
[IO.File]::WriteAllText((Join-Path $h 'settings.json'), $s)
[IO.File]::WriteAllText((Join-Path $h '.env'), 'CLAUDE_CODE_OAUTH_TOKEN=' + $token + $lf)
Write-Output '== summarizer test --backend codex'
& $exe summarizer test --backend codex 2>&1 | ForEach-Object { "$_" }
Write-Output "exit $LASTEXITCODE"
$repo = Join-Path $h 'repo'
if (-not (Test-Path $repo)) { git init -q $repo; git -C $repo -c user.name=t -c user.email=t@example.invalid commit -q --allow-empty -m init }
$tp = Join-Path $h 'transcript.jsonl'
$lines = @(
  '{"type":"user","message":{"role":"user","content":"Add a line about cargo build to the README."}}',
  '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Added a Build section to README.md that says to run cargo build."}]}}',
  '{"type":"system","subtype":"turn_duration","durationMs":1200}'
)
[IO.File]::WriteAllText($tp, ($lines -join $lf) + $lf)
function Hook([string]$Kind, [string]$Event, [string]$Sid, [hashtable]$More = @{}) {
  $b = @{ session_id = $Sid; cwd = $repo; transcript_path = $tp; hook_event_name = $Event } + $More
  ($b | ConvertTo-Json -Compress) | & $exe hook claude $Kind 2>&1 | ForEach-Object { "$_" }
}
# Claude Code gives its hooks CLAUDE_PROJECT_DIR; without it a Claude session is not registered
$env:CLAUDE_PROJECT_DIR = $repo
$log = Join-Path $h 'logs\hook.log'
$logStart = if (Test-Path $log) { @(Get-Content $log).Count } else { 0 }
$sid = 'fallback-' + [guid]::NewGuid().ToString('N').Substring(0, 8)
Write-Output '== hooks'
Hook 'session-start' 'SessionStart' $sid @{ source = 'startup' } | Out-Null
Hook 'prompt' 'UserPromptSubmit' $sid @{ prompt = 'Add a line about cargo build to the README.' } | Out-Null
Hook 'stop' 'Stop' $sid @{ stop_hook_active = $false } | Out-Null
$db = Join-Path $h 'membaton.db'
$q = "import sqlite3,sys;c=sqlite3.connect(sys.argv[1]);[print(r) for r in c.execute('select backend,model,outcome,in_chars,in_tokens,out_tokens,latency_ms from summary_log where session_id=? order by rowid',(sys.argv[2],))]"
$deadline = (Get-Date).AddMinutes(5)
do { Start-Sleep 15; $rows = & python -I -c $q $db $sid } until (($rows -match "'(written|skip|rejected)'") -or (Get-Date) -gt $deadline)
Write-Output '== summary_log rows of the session'
$rows
Write-Output '== next session-start answer'
Hook 'session-start' 'SessionStart' ('next-' + $sid) @{ source = 'startup' }
if (Test-Path $log) { @(Get-Content $log) | Select-Object -Skip $logStart | ForEach-Object { "hook.log: $_" } }
& $exe daemon stop 2>&1 | ForEach-Object { "$_" }
Write-Output '== secret check (made-up token, links skipped)'
$files = Get-ChildItem -Path $h -Recurse -File -Force | Where-Object { $_.Name -ne '.env' -and -not $_.LinkType }
$hit = $files | Where-Object { [IO.File]::ReadAllText($_.FullName).Contains($token) } | ForEach-Object { $_.FullName.Substring($h.Length) }
if ($hit) { "found in: $hit" } else { "token not found in $($files.Count) files" }
Write-Output '== summarizer detect (reads only whether the login files exist)'
& $exe summarizer detect 2>&1 | ForEach-Object { "$_" }
Write-Output "exit $LASTEXITCODE"
