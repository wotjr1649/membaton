# 0013 era spike: which MCP protocol era a logged-in Claude Code uses. Run in a pwsh 7 terminal where claude is logged in:
#   pwsh -File spikes/host-check/era-check.ps1 -Out <new folder under %LOCALAPPDATA%\membaton-test> [-Model haiku]
# Isolated as claude-check.ps1 (--setting-sources project, --strict-mcp-config, test folders only).
#   era1: the debug membaton relay through the plugin's cmd.exe line (--home <test home> added) with the test plugin copy's hooks
#         (they start the test daemon), as c8. Nothing may stand between Claude and the relay, which names its host process: the
#         protocol version is read from doctor's mcp line.
# The era2 and era3 servers run behind relaylog.py, whose <case>-mcp.jsonl holds methods, ids, protocol versions and error codes
# (no content).
#   era2: mcpstub.py legacy (server/discover -32601, initialize 2025-11-25).  era3: mcpstub.py modern (2026-07-28 only).
# Needs target\debug\membaton.exe (cargo build first). Ends by printing the test home's membaton doctor mcp lines (doctor-mcp.txt).
param([Parameter(Mandatory)][string]$Out, [string]$Model = 'haiku')
$ErrorActionPreference = 'Stop'
$Out = [IO.Path]::GetFullPath($Out)
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$OutputEncoding = [Text.Encoding]::UTF8
$here = $PSScriptRoot
$repo = [IO.Path]::GetFullPath((Join-Path $here '..\..'))
if (-not $Out.StartsWith((Join-Path $env:LOCALAPPDATA 'membaton-test'), [StringComparison]::OrdinalIgnoreCase)) { throw "Out must be under %LOCALAPPDATA%\membaton-test" }
$py = (Get-Command python).Source
$relaylog = Join-Path $here 'relaylog.py'
$stub = Join-Path $here 'mcpstub.py'
function FreePort { $l = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0); $l.Start(); $p = $l.LocalEndpoint.Port; $l.Stop(); $p }
function Save($obj, $name) { $f = Join-Path $Out $name; $obj | ConvertTo-Json -Depth 12 | Set-Content -Encoding utf8NoBOM $f; $f }
$work = Join-Path $Out 'work'
$mbHome = Join-Path $Out 'mbhome'
if ($mbHome -match '\s') { throw "the test home path must have no space: $mbHome" }
New-Item -ItemType Directory -Force $work, $mbHome | Out-Null
(@{ daemon = @{ port = (FreePort) } } | ConvertTo-Json -Compress) | Set-Content -Encoding utf8NoBOM -LiteralPath (Join-Path $mbHome 'settings.json')
$mb = Join-Path $repo 'target\debug\membaton.exe'
$la = Join-Path $Out 'la space 한글'
New-Item -ItemType Directory -Force (Join-Path $la 'membaton\bin') | Out-Null
Copy-Item -LiteralPath $mb (Join-Path $la 'membaton\bin\membaton.exe')
$plug = Join-Path $Out 'plugin-claude'
Copy-Item -Recurse -LiteralPath (Join-Path $repo 'plugin\claude') $plug
git -C $work init -q
git -C $work -c user.name=membaton-test -c user.email=test@invalid commit -q --allow-empty -m era
"claude --version: $(& claude --version)" | Tee-Object (Join-Path $Out 'version.txt')

function Run-Era($tag, $server, $prompt, [string[]]$Extra = @()) {
  $sf = Save @{} "$tag-settings.json"
  $mf = Save @{ mcpServers = $server } "$tag-mcp.json"
  $t0 = Get-Date
  Push-Location $work
  try {
    $prompt | & claude -p --no-session-persistence --model $Model --setting-sources project --strict-mcp-config --mcp-config $mf --settings $sf --output-format stream-json --verbose --debug-file (Join-Path $Out "$tag-debug.log") --allowedTools 'mcp__membaton' 'mcp__mbera' @Extra > (Join-Path $Out "$tag-stream.jsonl")
    $code = $LASTEXITCODE
  } finally { Pop-Location }
  $final = Get-Content -LiteralPath (Join-Path $Out "$tag-stream.jsonl") | Where-Object { $_ -match '"type"\s*:\s*"result"' } | ForEach-Object { ($_ | ConvertFrom-Json).result }
  Write-Host "$tag done: exit=$code, $([int]((Get-Date) - $t0).TotalSeconds)s; final: $final"
}

$env:MEMBATON_TEST_HOME = $mbHome
$savedLa = $env:LOCALAPPDATA; $env:LOCALAPPDATA = $la
try {
  $mcp1 = Get-Content -Raw -LiteralPath (Join-Path $plug '.mcp.json') | ConvertFrom-Json -AsHashtable
  $mcp1.mcpServers.membaton.args[3] += " --home $mbHome"
  Run-Era 'era1' $mcp1.mcpServers 'Harness test. Call the membaton memory_recall tool once with query era and print whether it succeeded or its exact error, then reply DONE.' @('--plugin-dir', $plug)
  foreach ($c in @(@('era2', 'legacy'), @('era3', 'modern'))) {
    $args2 = @('-I', $relaylog, (Join-Path $Out "$($c[0])-mcp.jsonl"), $py, '-I', $stub, $c[1])
    Run-Era $c[0] @{ mbera = @{ command = $py; args = $args2 } } 'Harness test. Call the mbera ping_era tool once and print its exact result or exact error, then reply DONE.'
  }
} finally {
  $env:LOCALAPPDATA = $savedLa
  & $mb daemon stop | Out-Host
  # The test home's doctor mcp lines (0013 spec 5); CODEX_HOME and CLAUDE_CONFIG_DIR name missing test folders, so doctor reads no host home.
  $savedCodex = $env:CODEX_HOME; $savedClaude = $env:CLAUDE_CONFIG_DIR
  $env:CODEX_HOME = Join-Path $Out 'no-codex-home'; $env:CLAUDE_CONFIG_DIR = Join-Path $Out 'no-claude-config'
  try { $doc = @(& $mb doctor 2>&1 | ForEach-Object { "$_" } | Where-Object { $_ -match '^\[\w+\] mcp: ' }) } finally { $env:CODEX_HOME = $savedCodex; $env:CLAUDE_CONFIG_DIR = $savedClaude }
  $doc | Set-Content -Encoding utf8NoBOM -LiteralPath (Join-Path $Out 'doctor-mcp.txt')
  $doc | ForEach-Object { Write-Host $_ }
  Remove-Item Env:MEMBATON_TEST_HOME
}
Write-Host 'ERA-CHECK-END'
