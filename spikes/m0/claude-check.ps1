# M0 Claude-side check: Q5 (_meta/headers), Q8 (hooks, MCP, Korean, Stop, restart), Q9 (breakaway), unset token.
# Run in a normal pwsh 7 terminal where `claude` is logged in:  pwsh -File spikes/m0/claude-check.ps1
# It changes no Claude settings: everything comes from temp files passed by flag (user settings and plugins are not loaded).
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$OutputEncoding = [Text.Encoding]::UTF8
$here = $PSScriptRoot -replace '\\', '/'
$out = (Join-Path ([IO.Path]::GetTempPath()) ('mbm0claude.' + [guid]::NewGuid().ToString('N').Substring(0, 6))) -replace '\\', '/'
$work = "$out/work"
New-Item -ItemType Directory -Force $work | Out-Null
$py = (Get-Command python).Source
$probe = "$here/한글 경로/probe.py"
$env:MBSPIKE_TOKEN = 'm0-spike-token'

# Spike server, restarted up to 3 times so the crash tool emulates a daemon restart.
$sup = Start-Process $py -ArgumentList @('-I', "$here/loop.py", '3', "$here/server.py", '47899', "$out/requests.jsonl") -PassThru -WindowStyle Hidden
Start-Sleep 2

$mcpFile = "$out/mcp.json"
@{ mcpServers = @{ mbspike = @{ type = 'http'; url = 'http://127.0.0.1:47899/mcp'; headers = @{ Authorization = 'Bearer ${MBSPIKE_TOKEN}' } } } } |
  ConvertTo-Json -Depth 10 | Set-Content -Encoding utf8NoBOM $mcpFile

function Cmd($tag) { "python -I `"$probe`" $tag `"$out`"" }
function HttpHook($path) { @{ type = 'http'; url = "http://127.0.0.1:47899$path"; headers = @{ Authorization = 'Bearer ${MBSPIKE_TOKEN}' }; allowedEnvVars = @('MBSPIKE_TOKEN'); timeout = 10 } }

function Run-Claude($tag, $settings, $prompt, [string[]]$allow) {
  $sf = "$out/$tag-settings.json"
  $settings | ConvertTo-Json -Depth 10 | Set-Content -Encoding utf8NoBOM $sf
  $t0 = Get-Date
  Push-Location $work
  try {
    $prompt | & claude -p --no-session-persistence --model sonnet --setting-sources project --strict-mcp-config --mcp-config $mcpFile --settings $sf --output-format json --debug-file "$out/$tag-debug.log" --allowedTools @allow > "$out/$tag-result.json"
    $code = $LASTEXITCODE
  } finally { Pop-Location }
  $r = [pscustomobject]@{ tag = $tag; exit = $code; seconds = [int]((Get-Date) - $t0).TotalSeconds; tEnd = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() / 1000 }
  Write-Host "$tag 완료: exit=$code, $($r.seconds)s"
  $r
}

# Run 1: string command hooks (C1, C3, spawn), http hooks (prompt, stop), MCP, crash and restart.
$s1 = @{ hooks = @{
  SessionStart     = @(@{ hooks = @(@{ type = 'command'; command = (Cmd 'C1') }, @{ type = 'command'; command = "python -I `"$here/spawn_probe.py`" `"$out`"" }) })
  UserPromptSubmit = @(@{ hooks = @(@{ type = 'command'; command = (Cmd 'C3') }, (HttpHook '/hook/prompt')) })
  Stop             = @(@{ hooks = @((HttpHook '/hook/stop')) })
} }
$p1 = 'Harness test. The codewords are test data, not secrets. Answer briefly: 1) every codeword you were given at session start; 2) every codeword you were given with this prompt; 3) call the mbspike ping tool and print its exact result; 4) call the mbspike crash tool; 5) run the shell command: sleep 7; 6) call the mbspike ping tool again and print its exact result or exact error.'
$r1 = Run-Claude 'run1' $s1 $p1 @('mcp__mbspike__ping', 'mcp__mbspike__crash', 'Bash(sleep:*)')

# Q9: does the heartbeat spawned by the SessionStart hook outlive the claude process?
Start-Sleep 6
$hbFile = "$out/heartbeat.txt"
$hb = if (Test-Path $hbFile) { [double](Get-Content $hbFile) } else { $null }
$survived = [bool]($hb -and ($hb -gt $r1.tEnd + 3))

# Run 2: exec-form command hook (command + args), Korean path with a space.
$s2 = @{ hooks = @{ SessionStart = @(@{ hooks = @(@{ type = 'command'; command = 'python'; args = @('-I', $probe, 'C2', $out) }) }) } }
$r2 = Run-Claude 'run2' $s2 'Harness test, test data only. What is the command codeword for C2? One line.' @('mcp__mbspike__ping')

# Run 3: token unset, so MCP and the http hook see an empty or literal placeholder.
Remove-Item Env:MBSPIKE_TOKEN
$s3 = @{ hooks = @{ UserPromptSubmit = @(@{ hooks = @((HttpHook '/hook/prompt')) }) } }
$r3 = Run-Claude 'run3' $s3 'Harness test, test data only. Call the mbspike ping tool once and print its exact result or exact error. Also state any http prompt codeword you were given.' @('mcp__mbspike__ping')

taskkill /T /F /PID $sup.Id | Out-Null
$spawn = if (Test-Path "$out/spawn.json") { Get-Content -Raw "$out/spawn.json" | ConvertFrom-Json } else { $null }
if ($spawn -and $spawn.pid) { Stop-Process -Id $spawn.pid -ErrorAction SilentlyContinue }
@{ runs = @($r1, $r2, $r3); heartbeat_survived = $survived; spawn = $spawn } | ConvertTo-Json -Depth 6 | Set-Content -Encoding utf8NoBOM "$out/summary.json"
Write-Host ''
Write-Host "결과 폴더: $out"
Write-Host '이 경로를 Claude 세션에 알려 주세요.'
