# 0003 D0 checks that need no host session, run in pwsh 7 after cargo build and cargo build --release:
#   pwsh -File spikes/distribution/local-checks.ps1 [-Part all|h1|h2|h3|h4] [-Repeat 10]
# h1: the draft hook lines in Git Bash, Windows PowerShell and pwsh with a fake exe (echo.exe), no exe and a non-executable
#     file, under both test LOCALAPPDATA paths: bytes, exit codes, the session-start bootstrap through each shell, and the
#     time per hook against the direct exec form. h2: the Claude headersHelper line through cmd.exe /d /s /c as Claude runs it.
# h3: LOCALAPPDATA, GetFolderPath and the Known Folder compared; Defender state; a newly copied release build's first runs;
#     install.ps1 -Source with the release build and its refusals. h4: H4's handoff bind with a script connection only.
# Results: a folder under %LOCALAPPDATA%\membaton-test\d0, summary in local-summary.json.
param([ValidateSet('all', 'h1', 'h2', 'h3', 'h4')][string]$Part = 'all', [int]$Repeat = 10)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$OutputEncoding = [Text.Encoding]::UTF8
. (Join-Path $PSScriptRoot 'd0lib.ps1')
$mb = Join-Path $D0Repo 'target\debug\membaton.exe'
$relExe = Join-Path $D0Repo 'target\release\membaton.exe'
foreach ($f in $mb, $relExe) { if (-not (Test-Path -LiteralPath $f)) { throw "build first: $f" } }
$out = New-D0Out 'local'
$tools = Build-D0Tools $out
$res = [ordered]@{ out = $out; part = $Part }
function Want($p) { $Part -eq 'all' -or $Part -eq $p }
function Utf8($b) { [Text.Encoding]::UTF8.GetString($b) }
function ShellArgs($sh, $line) { if ($sh -eq 'bash') { , @('-c', $line) } else { , @('-NoProfile', '-NonInteractive', '-Command', $line) } }

if (Want 'h1') {
  $src = Join-Path $out 'source\membaton.exe'  # a fresh copy of the debug build stands for the download (-Source)
  New-Item -ItemType Directory -Force -Path (Split-Path $src) | Out-Null
  Copy-Item -LiteralPath $mb -Destination $src
  $sha = D0Sha $src
  $pc = New-D0Plugin 'claude' (Join-Path $out 'plugin-claude') '0.0.1' $sha -TestLine
  $px = New-D0Plugin 'codex' (Join-Path $out 'plugin-codex') '0.0.1' $sha -TestLine
  $pwshExe = (Get-Command pwsh).Source
  $lines = [ordered]@{
    bash       = @{ file = (Get-D0Bash); prompt = (Get-D0HookLine $pc 'UserPromptSubmit'); start = (Get-D0HookLine $pc 'SessionStart'); root = 'CLAUDE_PLUGIN_ROOT'; plugin = $pc }
    powershell = @{ file = 'powershell.exe'; prompt = (Get-D0HookLine $px 'UserPromptSubmit'); start = (Get-D0HookLine $px 'SessionStart'); root = 'PLUGIN_ROOT'; plugin = $px }
    pwsh       = @{ file = $pwshExe; prompt = (Get-D0HookLine $px 'UserPromptSubmit'); start = (Get-D0HookLine $px 'SessionStart'); root = 'PLUGIN_ROOT'; plugin = $px }
  }
  $in = [Text.Encoding]::UTF8.GetBytes((@{ hook_event_name = 'UserPromptSubmit'; prompt = '바톤 한글 입력 검사: ''single'' "double" $dollar %percent% ^caret &amp (paren)' } | ConvertTo-Json -Compress))
  $h1 = @()
  foreach ($la in $D0Las) {
    foreach ($kind in 'echo', 'none', 'bad') {
      Set-D0Exe $la $kind $tools $out
      foreach ($sh in $lines.Keys) {
        $L = $lines[$sh]
        $r = Invoke-D0Bytes $L.file (ShellArgs $sh $L.prompt) @{ LOCALAPPDATA = $la } $in
        $h1 += [pscustomobject]@{ la = $la; exe = $kind; shell = $sh; event = 'prompt'; exit = $r.exit; bytes_equal = ([Convert]::ToBase64String($r.out) -eq [Convert]::ToBase64String($in)); out_len = $r.out.Length; err = $r.err.Trim(); ms = $r.ms }
      }
    }
    foreach ($sh in $lines.Keys) {
      foreach ($kind in 'none', 'bad') {
        Set-D0Exe $la $kind $tools $out
        $L = $lines[$sh]
        $r = Invoke-D0Bytes $L.file (ShellArgs $sh $L.start) @{ LOCALAPPDATA = $la; ($L.root) = $L.plugin; MEMBATON_D0_SOURCE = $src } ([Text.Encoding]::UTF8.GetBytes('{"hook_event_name":"SessionStart"}'))
        $inst = Join-Path $la 'membaton\bin\membaton.exe'
        $h1 += [pscustomobject]@{ la = $la; exe = $kind; shell = $sh; event = 'session-start'; exit = $r.exit; stdout = (Utf8 $r.out); err = $r.err.Trim(); ms = $r.ms
          installed_sha_ok = ((Test-Path -LiteralPath $inst) -and (D0Sha $inst) -eq $sha); files = @(Get-ChildItem -LiteralPath (Join-Path $la 'membaton\bin') -Name -ErrorAction SilentlyContinue) }
      }
    }
  }
  $res.h1_cases = $h1
  # Time per hook: the direct exec form against each line, echo.exe installed under the first path.
  $la = $D0Las[0]
  Set-D0Exe $la 'echo' $tools $out
  $exe = Join-Path $la 'membaton\bin\membaton.exe'
  $forms = [ordered]@{ direct = @($exe, @('hook', 'claude', 'prompt')) }
  foreach ($sh in $lines.Keys) { $forms[$sh] = @($lines[$sh].file, (ShellArgs $sh $lines[$sh].prompt)) }
  $timing = [ordered]@{}
  foreach ($k in $forms.Keys) {
    $ms = @(1..$Repeat | ForEach-Object { (Invoke-D0Bytes $forms[$k][0] $forms[$k][1] @{ LOCALAPPDATA = $la } $in).ms }) | Sort-Object
    $timing[$k] = [ordered]@{ median_ms = $ms[[int][math]::Floor($ms.Count / 2)]; min_ms = $ms[0]; max_ms = $ms[-1]; n = $ms.Count }
  }
  $res.h1_timing = $timing
  foreach ($la in $D0Las) { Set-D0Exe $la 'none' $tools $out }
}

if (Want 'h2') {
  $helper = (Get-Content -Raw -LiteralPath (Join-Path $D0Dist 'plugin\claude\.mcp.json') | ConvertFrom-Json).mcpServers.membaton.headersHelper
  $h2 = @()
  foreach ($la in $D0Las) {
    foreach ($kind in 'none', 'bad', 'probe') {
      Set-D0Exe $la $kind $tools $out 'h2'
      $r = Invoke-D0Bytes $env:ComSpec ('/d /s /c "' + $helper + '"') @{ LOCALAPPDATA = $la }
      $h2 += [pscustomobject]@{ la = $la; exe = $kind; exit = $r.exit; stdout = (Utf8 $r.out).Trim(); err = $r.err.Trim() }
    }
    Set-D0Exe $la 'none' $tools $out
  }
  $res.h2_cases = $h2
  $res.h2_probe_argv = @(D0Jsonl (Join-Path $out 'helper.jsonl') | Where-Object { -not $_.end } | ForEach-Object { , $_.argv })
}

if (Want 'h3') {
  $f = [ordered]@{ env = $env:LOCALAPPDATA; get_folder_path = [Environment]::GetFolderPath('LocalApplicationData'); known_folder = (Get-D0KnownLocalAppData) }
  $f.all_equal = ($f.env -eq $f.get_folder_path) -and ($f.get_folder_path -eq $f.known_folder)
  $f.windows_powershell_get_folder_path = (& powershell.exe -NoProfile -NonInteractive -Command '[Environment]::GetFolderPath(''LocalApplicationData'')' | Out-String).Trim()
  $res.h3_folders = $f
  try { $res.h3_defender = Get-MpComputerStatus | Select-Object AMRunningMode, AntivirusEnabled, RealTimeProtectionEnabled, OnAccessProtectionEnabled, IsTamperProtected }
  catch { $res.h3_defender = 'unavailable: ' + $_.Exception.Message }
  $res.h3_smart_app_control = (Get-ItemProperty -LiteralPath 'HKLM:\SYSTEM\CurrentControlSet\Control\CI\Policy' -Name VerifiedAndReputablePolicyState -ErrorAction SilentlyContinue).VerifiedAndReputablePolicyState
  # Defender's first scan: a newly copied release build, started three times.
  $dir = Join-Path $out 'defender-copy'
  New-Item -ItemType Directory -Force -Path $dir | Out-Null
  $copy = Join-Path $dir 'membaton.exe'
  $tc = Measure-Command { Copy-Item -LiteralPath $relExe -Destination $copy }
  $res.h3_copy_ms = [math]::Round($tc.TotalMilliseconds, 1)
  $res.h3_first_runs = @(foreach ($i in 1..3) { $r = Invoke-D0Bytes $copy @('--version'); [pscustomobject]@{ run = $i; ms = $r.ms; exit = $r.exit; out = (Utf8 $r.out).Trim() } })
  # install.ps1 -Source with another new copy of the release build, through Windows PowerShell, then the installed file's first runs.
  $src = Join-Path $out 'release-source\membaton.exe'
  New-Item -ItemType Directory -Force -Path (Split-Path $src) | Out-Null
  Copy-Item -LiteralPath $relExe -Destination $src
  $relSha = D0Sha $relExe
  $pl = New-D0Plugin 'claude' (Join-Path $out 'plugin-h3') '0.0.1' $relSha
  $ps1 = Join-Path $pl 'scripts\install.ps1'
  function Boot([string]$Dir, [string]$Source, [hashtable]$Env = @{}, [string]$Script = $ps1) {
    $a = @('-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', $Script)
    if ($Dir) { $a += @('-InstallDir', $Dir) }
    if ($Source) { $a += @('-Source', $Source) }
    $r = Invoke-D0Bytes 'powershell.exe' $a $Env
    [pscustomobject]@{ exit = $r.exit; ms = $r.ms; stdout = (Utf8 $r.out); err = $r.err.Trim(); files = @(if ($Dir) { Get-ChildItem -LiteralPath $Dir -Name -ErrorAction SilentlyContinue }) }
  }
  $idir = Join-Path $out 'install-h3\bin'
  $b = [ordered]@{}
  $b.install = Boot $idir $src
  $b.installed_first_runs = @(foreach ($i in 1..2) { $r = Invoke-D0Bytes (Join-Path $idir 'membaton.exe') @('--version'); [pscustomobject]@{ run = $i; ms = $r.ms; exit = $r.exit } })
  $b.exe_present = Boot $idir $src
  $b.hash_mismatch = Boot (Join-Path $out 'install-mismatch\bin') $mb
  $b.known_folder_differs = Boot '' $src @{ LOCALAPPDATA = $D0Las[0] }
  $swap = Join-Path $out 'install-swap\bin'
  New-Item -ItemType Directory -Force -Path $swap | Out-Null
  D0Write (Join-Path $swap ('membaton.old-' + [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() + '.exe')) 'old'
  $b.recent_old_exe = Boot $swap $src
  $badRel = New-D0Plugin 'claude' (Join-Path $out 'plugin-badrel') '0.0.1' $relSha
  $rj = Join-Path $badRel 'release.json'
  D0Write $rj ((Get-Content -Raw -LiteralPath $rj).Replace('/v0.0.1/', '/v0.0.9/'))
  $b.invalid_release_json = Boot (Join-Path $out 'install-badrel\bin') $src @{} (Join-Path $badRel 'scripts\install.ps1')
  $res.h3_bootstrap = $b
}

if (Want 'h4') { $res.h4_script_only = Test-D0Handoff $out 'h4-script' $mb $null }

D0Save $res (Join-Path $out 'local-summary.json')
Write-Host "Result folder: $out"
