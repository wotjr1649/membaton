# Real runs of the claude, anthropic and openai summarizer backends (plan M3s tests, last bullet), from a normal
# (not elevated) pwsh, with the debug build and a test home holding the user's .env. Prints each summarizer test's
# output, the summary_log rows, MemBaton's Claude folder listing, and whether any .env value appears in the test
# home's logs or database (found/not found only; no value is printed).
param([string]$TestHome = "$env:LOCALAPPDATA\membaton-test\summarizer-home", [int]$Port = 47621)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8; $OutputEncoding = [Text.Encoding]::UTF8
$exe = (Resolve-Path (Join-Path $PSScriptRoot '..\..\target\debug\membaton.exe')).Path
$env:MEMBATON_TEST_HOME = $TestHome
foreach ($b in 'claude', 'anthropic', 'openai') {
    $s = @{ daemon = @{ port = $Port }; summarizer = @{ backends = @($b) } } | ConvertTo-Json -Depth 3
    [IO.File]::WriteAllText((Join-Path $TestHome 'settings.json'), $s)
    Write-Output "== $b"
    & $exe summarizer test 2>&1 | ForEach-Object { "$_" }
    Write-Output "exit $LASTEXITCODE"
}
& $exe daemon stop 2>&1 | ForEach-Object { "$_" }
Write-Output '== summary_log'
$db = Get-ChildItem -Path $TestHome -Filter membaton.db -File -Recurse | Select-Object -First 1
if ($db) { & python -I -c "import sqlite3,sys;c=sqlite3.connect(sys.argv[1]);[print(r) for r in c.execute('select backend,model,outcome,in_chars,in_tokens,out_tokens,latency_ms from summary_log order by rowid')]" $db.FullName }
Write-Output '== claude-home'
$ch = Join-Path $TestHome 'state\claude-home'
if (Test-Path $ch) { Get-ChildItem -Path $ch -Recurse -Force | ForEach-Object { "{0} {1}" -f $_.FullName.Substring($ch.Length), $(if ($_.LinkType) { $_.LinkType } else { $_.Length }) } }
Write-Output '== secret check'
$vals = Get-Content (Join-Path $TestHome '.env') | Where-Object { $_ -match '^\s*[A-Z_]+\s*=' } | ForEach-Object { ($_ -split '=', 2)[1].Trim().Trim('"').Trim("'") } | Where-Object { $_.Length -ge 8 }
$files = Get-ChildItem -Path $TestHome -Recurse -File -Force | Where-Object { $_.Name -ne '.env' -and $_.FullName -notlike "*\claude-home\*" }
$hit = $false
foreach ($f in $files) { $t = [IO.File]::ReadAllText($f.FullName); foreach ($v in $vals) { if ($t.Contains($v)) { "found in $($f.Name)"; $hit = $true } } }
if (-not $hit) { 'no .env value found in the test home (claude-home excluded)' }
