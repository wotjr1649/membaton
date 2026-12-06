# Follow-up real runs after M3s-c2 and M3s-c3, from a normal (not elevated) pwsh with the debug build:
# 1. link-home (no .env): codex logs in through the link an elevated run made; the link must stay a link.
#    (claude has no link since U38: it logs in only with CLAUDE_CODE_OAUTH_TOKEN, as in 2.)
# 2. fake-home: claude with a made-up CLAUDE_CODE_OAUTH_TOKEN, to see how the CLI rejects a token.
# 3. The summarizer-home secret check again, now over MemBaton's Claude folder too (links skipped, never read).
# Prints results only; no .env value is printed.
param([string]$Base = "$env:LOCALAPPDATA\membaton-test")
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8; $OutputEncoding = [Text.Encoding]::UTF8
$exe = (Resolve-Path (Join-Path $PSScriptRoot '..\..\target\debug\membaton.exe')).Path
function Test-Run([string]$TestHome, [string]$Backend, [int]$Port) {
    $env:MEMBATON_TEST_HOME = $TestHome
    $s = @{ daemon = @{ port = $Port }; summarizer = @{ backends = @($Backend) } } | ConvertTo-Json -Depth 3
    [IO.File]::WriteAllText((Join-Path $TestHome 'settings.json'), $s)
    Write-Output "== $Backend in $(Split-Path $TestHome -Leaf)"
    & $exe summarizer test 2>&1 | ForEach-Object { "$_" }
    Write-Output "exit $LASTEXITCODE"
}
function Show-Log([string]$TestHome) {
    $db = Get-ChildItem -Path $TestHome -Filter membaton.db -File -Recurse | Select-Object -First 1
    if ($db) { & python -I -c "import sqlite3,sys;c=sqlite3.connect(sys.argv[1]);[print(r) for r in c.execute('select backend,model,outcome,in_chars,in_tokens,out_tokens,latency_ms from summary_log order by rowid')]" $db.FullName }
    Get-ChildItem -Path $TestHome -Filter hook.log -File -Recurse | ForEach-Object { Get-Content $_.FullName | Select-String -SimpleMatch 'claude result' | ForEach-Object { "log: $_" } }
}
$link = Join-Path $Base 'link-home'
Test-Run $link 'codex' 47631
foreach ($p in @('state\codex-home\auth.json')) {
    $i = Get-Item -LiteralPath (Join-Path $link $p) -Force -ErrorAction SilentlyContinue
    Write-Output ("link {0}: {1}" -f $p, $(if (-not $i) { 'missing' } elseif ($i.LinkType) { "$($i.LinkType) -> $($i.Target)" } else { 'REGULAR FILE (replaced)' }))
}
Show-Log $link
$env:MEMBATON_TEST_HOME = $link; & $exe daemon stop 2>&1 | ForEach-Object { "$_" }
$fake = Join-Path $Base 'fake-home'
Test-Run $fake 'claude' 47641
Show-Log $fake
$env:MEMBATON_TEST_HOME = $fake; & $exe daemon stop 2>&1 | ForEach-Object { "$_" }
Write-Output '== secret check (summarizer-home, Claude folder included, links skipped)'
$sh = Join-Path $Base 'summarizer-home'
$vals = Get-Content (Join-Path $sh '.env') | Where-Object { $_ -match '^\s*[A-Z_]+\s*=' } | ForEach-Object { ($_ -split '=', 2)[1].Trim().Trim('"').Trim("'") } | Where-Object { $_.Length -ge 8 }
$files = Get-ChildItem -Path $sh -Recurse -File -Force | Where-Object { $_.Name -ne '.env' -and -not $_.LinkType }
$hit = $false
foreach ($f in $files) { $t = [IO.File]::ReadAllText($f.FullName); foreach ($v in $vals) { if ($t.Contains($v)) { "found in $($f.FullName.Substring($sh.Length))"; $hit = $true } } }
if (-not $hit) { "no .env value found in $($files.Count) files" }
