# Shared helpers for the 0003 D0 host checks, dot-sourced by spikes/distribution/local-checks.ps1 and by the d0 sets of
# spikes/host-check/claude-check.ps1 and codex-check.ps1. Everything is written under %LOCALAPPDATA%\membaton-test; host
# configuration, the real install folder and the real ~/.membaton are not touched (MEMBATON_TEST_HOME, debug builds only).
$D0Dist = $PSScriptRoot
$D0Repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
$D0Root = Join-Path $env:LOCALAPPDATA 'membaton-test\d0'
# Both scripts share the test LOCALAPPDATA folders under $D0Root, so only one d0 run at a time (released when the process ends).
New-Item -ItemType Directory -Force -Path $D0Root | Out-Null
try { $script:D0Lock = [IO.File]::Open((Join-Path $D0Root 'run.lock'), 'OpenOrCreate', 'ReadWrite', 'None') }
catch { throw 'Another d0 host-check run (claude-check or codex-check) is in progress; run them one after another.' }
# The two test LOCALAPPDATA paths: a space and Hangul; and & ( ) ^ ' $.
$D0Las = @((Join-Path $D0Root 'space and 한글'), (Join-Path $D0Root 'a&b (c) ^d ''e $f'))
$D0Py = (Get-Command python).Source

if (-not ('D0.Native' -as [type])) {
  Add-Type -Namespace D0 -Name Native -MemberDefinition @'
[DllImport("kernel32.dll", SetLastError = true)] public static extern IntPtr OpenProcess(uint access, bool inherit, int pid);
[DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)] public static extern bool QueryFullProcessImageNameW(IntPtr h, uint flags, System.Text.StringBuilder name, ref uint size);
[DllImport("kernel32.dll")] public static extern bool CloseHandle(IntPtr h);
[DllImport("shell32.dll")] public static extern int SHGetKnownFolderPath(ref Guid id, uint flags, IntPtr token, out IntPtr path);
[DllImport("ole32.dll")] public static extern void CoTaskMemFree(IntPtr p);
'@
}

function D0FreePort { $l = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0); $l.Start(); $p = $l.LocalEndpoint.Port; $l.Stop(); $p }
function D0Now { [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() / 1000 }
function D0Write([string]$Path, [string]$Text) { [IO.File]::WriteAllText($Path, $Text, [Text.UTF8Encoding]::new($false)) }
function D0Save($Obj, [string]$Path) { D0Write $Path ($Obj | ConvertTo-Json -Depth 12) }
function D0Sha([string]$Path) { (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant() }
function D0Jsonl([string]$Path) { if (Test-Path -LiteralPath $Path) { @(Get-Content -LiteralPath $Path -Encoding utf8 | Where-Object { $_ } | ForEach-Object { $_ | ConvertFrom-Json }) } else { @() } }

# A new result folder under membaton-test\d0.
function New-D0Out([string]$Name) {
  $o = Join-Path $D0Root ($Name + '-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
  New-Item -ItemType Directory -Force -Path $o | Out-Null
  $o
}

# The image name QueryFullProcessImageNameW reports (flags 0: Win32 path, 1: native path).
function Get-D0ImageName([int]$ProcessId, [uint32]$Flags = 0) {
  $h = [D0.Native]::OpenProcess(0x1000, $false, $ProcessId)
  if ($h -eq [IntPtr]::Zero) { return $null }
  try {
    $sb = [Text.StringBuilder]::new(1024); [uint32]$n = 1024
    if ([D0.Native]::QueryFullProcessImageNameW($h, $Flags, $sb, [ref]$n)) { $sb.ToString() } else { 'error ' + [Runtime.InteropServices.Marshal]::GetLastWin32Error() }
  } finally { [void][D0.Native]::CloseHandle($h) }
}

# FOLDERID_LocalAppData through SHGetKnownFolderPath.
function Get-D0KnownLocalAppData {
  $g = [Guid]'F1B32785-6FBA-4FCF-9D55-7B8E7F157091'; $p = [IntPtr]::Zero
  $hr = [D0.Native]::SHGetKnownFolderPath([ref]$g, 0, [IntPtr]::Zero, [ref]$p)
  if ($hr -ne 0) { return "HRESULT $hr" }
  try { [Runtime.InteropServices.Marshal]::PtrToStringUni($p) } finally { [D0.Native]::CoTaskMemFree($p) }
}

# Compiles the fake executables (needs rustc) and copies probe.py into <out>\tools.
function Build-D0Tools([string]$Out) {
  $t = Join-Path $Out 'tools'
  New-Item -ItemType Directory -Force -Path $t | Out-Null
  & rustc -O --edition 2021 (Join-Path $D0Dist 'echo.rs') -o (Join-Path $t 'echo.exe')
  if ($LASTEXITCODE) { throw 'rustc failed (echo.rs)' }
  & rustc -O --edition 2021 (Join-Path $D0Repo 'spikes\host-check\exe_shim.rs') -o (Join-Path $t 'shim.exe')
  if ($LASTEXITCODE) { throw 'rustc failed (exe_shim.rs)' }
  Copy-Item -LiteralPath (Join-Path $D0Repo 'spikes\host-check\probe.py'), (Join-Path $D0Repo 'spikes\host-check\server.py') -Destination $t
  $t
}

# A test variant of a draft plugin: the given version in its manifest and release.json (sha256: the test source file) and,
# with -TestLine, the session-start bootstrap given -InstallDir and -Source (its only difference from the shipped line).
function New-D0Plugin([string]$Kind, [string]$Dest, [string]$Version, [string]$Sha, [switch]$TestLine, [switch]$NoHooksKey) {
  if (Test-Path -LiteralPath $Dest) { Remove-Item -LiteralPath $Dest -Recurse -Force }
  Copy-Item -LiteralPath (Join-Path $D0Dist "plugin\$Kind") -Destination $Dest -Recurse
  $man = Join-Path $Dest ".$Kind-plugin\plugin.json"
  $m = Get-Content -Raw -LiteralPath $man | ConvertFrom-Json
  $m.version = $Version
  if ($NoHooksKey) { $m.PSObject.Properties.Remove('hooks') }
  D0Write $man ($m | ConvertTo-Json -Depth 5)
  $rel = [ordered]@{ version = $Version; api = 1; url = "https://github.com/wotjr1649/membaton/releases/download/v$Version/membaton.exe"; sha256 = $Sha }
  D0Write (Join-Path $Dest 'release.json') ($rel | ConvertTo-Json)
  if ($TestLine) {
    $hf = Join-Path $Dest 'hooks\hooks.json'
    $t = Get-Content -Raw -LiteralPath $hf
    if ($Kind -eq 'claude') { $old = '/scripts/install.ps1\" || true'; $new = '/scripts/install.ps1\" -InstallDir \"$LOCALAPPDATA/membaton/bin\" -Source \"$MEMBATON_D0_SOURCE\" || true' }
    else { $old = '\\scripts\\install.ps1\" }'; $new = '\\scripts\\install.ps1\" -InstallDir \"$env:LOCALAPPDATA\\membaton\\bin\" -Source \"$env:MEMBATON_D0_SOURCE\" }' }
    if (-not $t.Contains($old)) { throw "the session-start bootstrap was not found in $hf" }
    D0Write $hf $t.Replace($old, $new)
  }
  $Dest
}

# The hook command of one event in a plugin copy (Claude: command; Codex: commandWindows).
function Get-D0HookLine([string]$Plugin, [string]$Event) {
  $h = (Get-Content -Raw -LiteralPath (Join-Path $Plugin 'hooks\hooks.json') | ConvertFrom-Json).hooks.$Event[0].hooks[0]
  if ($h.commandWindows) { $h.commandWindows } else { $h.command }
}

# Puts the install folder of a test LOCALAPPDATA in a known state. Kind: none (no folder), echo (echo.exe), probe (exe_shim
# in front of probe.py, recording under <Out> with <Tag>), bad (a text file named membaton.exe), or a path to copy.
function Set-D0Exe([string]$La, [string]$Kind, [string]$Tools, [string]$Out, [string]$Tag = 'D0') {
  if (-not $La.StartsWith($D0Root, [StringComparison]::OrdinalIgnoreCase)) { throw "not a test LOCALAPPDATA: $La" }
  $mdir = Join-Path $La 'membaton'
  if (Test-Path -LiteralPath $mdir) { Remove-Item -LiteralPath $mdir -Recurse -Force }
  if ($Kind -eq 'none') { [IO.Directory]::CreateDirectory($La) | Out-Null; return }
  $bin = Join-Path $mdir 'bin'
  [IO.Directory]::CreateDirectory($bin) | Out-Null
  $exe = Join-Path $bin 'membaton.exe'
  switch ($Kind) {
    'echo' { Copy-Item -LiteralPath (Join-Path $Tools 'echo.exe') -Destination $exe }
    'bad' { D0Write $exe 'not an executable' }
    'probe' {
      Copy-Item -LiteralPath (Join-Path $Tools 'shim.exe') -Destination $exe
      D0Write (Join-Path $bin 'membaton.args') ((@($D0Py, '-I', (Join-Path $Tools 'probe.py'), 'hook', $Tag, $Out, 'd0') -join "`n") + "`n")
    }
    default { Copy-Item -LiteralPath $Kind -Destination $exe }
  }
}

# Runs a program with the given raw argument string or argument list, environment changes ($null removes) and stdin bytes;
# returns the exit code, the stdout bytes, stderr text and the elapsed milliseconds.
function Invoke-D0Bytes([string]$File, $Arguments, [hashtable]$Env = @{}, [byte[]]$In = @(), [int]$TimeoutMs = 60000) {
  $psi = [Diagnostics.ProcessStartInfo]::new($File)
  if ($Arguments -is [string]) { $psi.Arguments = $Arguments } else { foreach ($a in $Arguments) { $psi.ArgumentList.Add([string]$a) } }
  $psi.UseShellExecute = $false; $psi.RedirectStandardInput = $true; $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
  foreach ($k in $Env.Keys) { if ($null -eq $Env[$k]) { [void]$psi.Environment.Remove($k) } else { $psi.Environment[$k] = [string]$Env[$k] } }
  $sw = [Diagnostics.Stopwatch]::StartNew()
  $p = [Diagnostics.Process]::Start($psi)
  $ms = [IO.MemoryStream]::new()
  $copy = $p.StandardOutput.BaseStream.CopyToAsync($ms)
  $err = $p.StandardError.ReadToEndAsync()
  if ($In.Length) { $p.StandardInput.BaseStream.Write($In, 0, $In.Length) }
  $p.StandardInput.Close()
  if (-not $p.WaitForExit($TimeoutMs)) { $p.Kill($true); throw "timed out: $File" }
  $copy.Wait(); $sw.Stop()
  [pscustomobject]@{ exit = $p.ExitCode; out = $ms.ToArray(); err = $err.Result; ms = [math]::Round($sw.Elapsed.TotalMilliseconds, 1) }
}

# Git Bash as Claude finds it: CLAUDE_CODE_GIT_BASH_PATH, else <Git>\bin\bash.exe above git.exe.
function Get-D0Bash {
  if ($env:CLAUDE_CODE_GIT_BASH_PATH) { return $env:CLAUDE_CODE_GIT_BASH_PATH }
  $d = Split-Path (Get-Command git).Source
  while ($d -and -not (Test-Path -LiteralPath (Join-Path $d 'bin\bash.exe'))) { $d = Split-Path $d }
  if (-not $d) { throw 'Git Bash not found' }
  Join-Path $d 'bin\bash.exe'
}

# Connections on a port: the server side (local port) by state, and the client processes of established ones.
function Get-D0Conns([int]$Port) {
  $c = @(Get-NetTCPConnection -LocalPort $Port -ErrorAction SilentlyContinue)
  $clients = @(Get-NetTCPConnection -RemotePort $Port -State Established -ErrorAction SilentlyContinue | ForEach-Object { (Get-Process -Id $_.OwningProcess -ErrorAction SilentlyContinue).ProcessName })
  [pscustomobject]@{ t = D0Now; states = @($c | Group-Object State | ForEach-Object { "$($_.Name)=$($_.Count)" }); clients = $clients }
}

# Waits until a process whose name starts with one of the names holds an established connection to the port.
function Wait-D0Client([int]$Port, [string[]]$Names, [int]$Seconds = 120) {
  $end = (Get-Date).AddSeconds($Seconds)
  while ((Get-Date) -lt $end) {
    $c = (Get-D0Conns $Port).clients
    foreach ($n in $Names) { if ($c | Where-Object { $_ -like "$n*" }) { return $true } }
    Start-Sleep -Milliseconds 500
  }
  $false
}

# H4: a debug daemon in its own test home started from a copy, a script connection (bind_probe.py hold), optional host
# connections started by $Hold (given the port and the test home; it returns what to keep in the record), then: the copy
# renamed to membaton.old-<ms>.exe and the image name of the running daemon read, an exclusive bind loop armed, and
# /admin/shutdown through 'membaton daemon stop'; the TCP states are sampled until the bind succeeds or MaxBind seconds pass.
function Test-D0Handoff([string]$Out, [string]$Tag, [string]$Mb, [scriptblock]$Hold, [int]$MaxBind = 300) {
  if ($Mb -notmatch '\\target\\debug\\membaton\.exe$') { throw "H4 needs the debug build (MEMBATON_TEST_HOME): $Mb" }
  $mbHome = Join-Path $Out "$Tag-home"; $bin = Join-Path $Out "$Tag-bin"
  New-Item -ItemType Directory -Force -Path $mbHome, $bin | Out-Null
  $port = D0FreePort
  D0Write (Join-Path $mbHome 'settings.json') (@{ daemon = @{ port = $port } } | ConvertTo-Json -Compress)
  # daemon run needs the token file (ensure would create it); a random test token, never printed.
  D0Write (Join-Path $mbHome 'token') (-join ([Security.Cryptography.RandomNumberGenerator]::GetBytes(32) | ForEach-Object { $_.ToString('x2') }))
  $exe = Join-Path $bin 'membaton.exe'
  Copy-Item -LiteralPath $Mb -Destination $exe
  $log = Join-Path $Out "$Tag-bind.jsonl"
  $bp = Join-Path $D0Dist 'bind_probe.py'
  $r = [ordered]@{ tag = $Tag; port = $port }
  $saved = $env:MEMBATON_TEST_HOME; $env:MEMBATON_TEST_HOME = $mbHome
  $holder = $null; $d = $null
  try {
    $d = Start-Process -FilePath $exe -ArgumentList 'daemon', 'run' -PassThru -WindowStyle Hidden
    $end = (Get-Date).AddSeconds(30)
    while ((Get-Date) -lt $end -and -not (Get-NetTCPConnection -LocalPort $port -State Listen -ErrorAction SilentlyContinue)) { Start-Sleep -Milliseconds 200 }
    $r.daemon_pid = $d.Id
    $holder = Start-Process -FilePath $D0Py -ArgumentList '-I', $bp, 'hold', $port, 200, $log -PassThru -WindowStyle Hidden
    if ($Hold) { $r.hold = & $Hold $port $mbHome }
    Start-Sleep 2
    $r.before = Get-D0Conns $port
    $old = 'membaton.old-' + [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() + '.exe'
    Rename-Item -LiteralPath $exe -NewName $old
    $r.renamed_to = $old
    $r.image_win32 = Get-D0ImageName $d.Id 0
    $r.image_native = Get-D0ImageName $d.Id 1
    $binder = Start-Process -FilePath $D0Py -ArgumentList '-I', $bp, 'bind', $port, $MaxBind, $log -PassThru -WindowStyle Hidden
    Start-Sleep -Milliseconds 500
    $r.t_stop = D0Now
    $r.stop_output = (& $Mb daemon stop 2>&1 | Out-String).Trim()
    [void]$d.WaitForExit(20000)
    $r.t_exit = [DateTimeOffset]::new($d.ExitTime).ToUnixTimeMilliseconds() / 1000
    $samples = @()
    while (-not $binder.HasExited) { $samples += Get-D0Conns $port; Start-Sleep -Milliseconds 500 }
    $samples += Get-D0Conns $port
    $r.samples = $samples
    $b = D0Jsonl $log | Where-Object { $_.mode -eq 'bind' } | Select-Object -Last 1
    $r.bind = $b
    $r.bind_ok_after_exit = if ($b.ok_at) { [math]::Round($b.ok_at - $r.t_exit, 2) } else { $null }
    $r.hold_records = @(D0Jsonl $log | Where-Object { $_.mode -eq 'hold' })
  } finally {
    # The stop runs while MEMBATON_TEST_HOME still names the test home (never the real ~/.membaton).
    if ($d -and -not $d.HasExited) { & $Mb daemon stop 2>&1 | Out-Null }
    $env:MEMBATON_TEST_HOME = $saved
    if ($holder -and -not $holder.HasExited) { Stop-Process -Id $holder.Id -Force -ErrorAction SilentlyContinue }
  }
  [pscustomobject]$r
}

# A host session in the background: arguments as a list, environment changes ($null removes, '' sets empty), the prompt
# on stdin, stdout and stderr to <OutFile> and <OutFile>.err. Wait-D0Proc ends it after <Seconds>.
function Start-D0Proc([string]$File, [string[]]$Arguments, [hashtable]$Env = @{}, [string]$StdinText = '', [string]$OutFile, [string]$Cwd = (Get-Location).Path) {
  $psi = [Diagnostics.ProcessStartInfo]::new($File)
  foreach ($a in $Arguments) { $psi.ArgumentList.Add($a) }
  $psi.WorkingDirectory = $Cwd
  $psi.UseShellExecute = $false; $psi.RedirectStandardInput = $true; $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
  foreach ($k in $Env.Keys) { if ($null -eq $Env[$k]) { [void]$psi.Environment.Remove($k) } else { $psi.Environment[$k] = [string]$Env[$k] } }
  $p = [Diagnostics.Process]::Start($psi)
  $fo = [IO.File]::Create($OutFile); $fe = [IO.File]::Create("$OutFile.err")
  $t = @($p.StandardOutput.BaseStream.CopyToAsync($fo), $p.StandardError.BaseStream.CopyToAsync($fe))
  $b = [Text.UTF8Encoding]::new($false).GetBytes($StdinText)
  $p.StandardInput.BaseStream.Write($b, 0, $b.Length)
  $p.StandardInput.Close()
  [pscustomobject]@{ process = $p; tasks = $t; files = @($fo, $fe); t0 = Get-Date }
}
function Wait-D0Proc($H, [int]$Seconds = 300) {
  $killed = -not $H.process.WaitForExit($Seconds * 1000)
  if ($killed) { $H.process.Kill($true); $H.process.WaitForExit() }
  foreach ($t in $H.tasks) { $t.Wait() }
  foreach ($f in $H.files) { $f.Dispose() }
  [pscustomobject]@{ exit = $H.process.ExitCode; killed = $killed; seconds = [int]((Get-Date) - $H.t0).TotalSeconds }
}

# H5: Git repositories served over http on 127.0.0.1 (python -m http.server, dumb protocol): the plugin (both hosts' test
# folders, one tag per variant) and the marketplace (both catalogs, marketplace name d0). Returns the server process.
function D0G([string]$Dir) { & git -C $Dir -c core.autocrlf=false -c user.name=membaton-test -c user.email=test@invalid @args | Out-Null; if ($LASTEXITCODE) { throw "git $args failed" } }
function Start-D0Git([string]$Out, [string]$Sha) {
  $root = Join-Path $Out 'git'
  $script:D0Git = [ordered]@{ root = $root; plugin = (Join-Path $root 'plugin'); market = (Join-Path $root 'market'); port = (D0FreePort); sha = $Sha; rev = @{} }
  New-Item -ItemType Directory -Force -Path $D0Git.plugin, $D0Git.market | Out-Null
  D0G $D0Git.plugin init -q -b main
  D0G $D0Git.market init -q -b main
  $p = Start-Process -FilePath $D0Py -ArgumentList '-I', '-m', 'http.server', $D0Git.port, '--bind', '127.0.0.1', '--directory', $root -PassThru -WindowStyle Hidden
  Start-Sleep 1
  $p
}
function Add-D0PluginRev([string]$Version, [string]$Tag, [switch]$NoHooksKey, [string]$RelSha = $D0Git.sha) {
  foreach ($k in 'claude', 'codex') { New-D0Plugin $k (Join-Path $D0Git.plugin "plugin\$k") $Version $RelSha -TestLine -NoHooksKey:($NoHooksKey -and $k -eq 'codex') | Out-Null }
  D0G $D0Git.plugin add -A
  D0G $D0Git.plugin commit -q --allow-empty -m $Tag
  D0G $D0Git.plugin tag $Tag
  D0G $D0Git.plugin update-server-info
  $D0Git.rev[$Tag] = (& git -C $D0Git.plugin rev-parse HEAD).Trim()
}
function Set-D0Catalog([string]$Ref, [string]$Rev) {
  $u = "http://127.0.0.1:$($D0Git.port)/plugin/.git"
  $cx = [ordered]@{ name = 'd0'; interface = @{ displayName = 'MemBaton D0 test' }; plugins = @([ordered]@{ name = 'membaton'; source = [ordered]@{ source = 'git-subdir'; url = $u; path = 'plugin/codex'; ref = $Ref; sha = $Rev }; policy = [ordered]@{ installation = 'AVAILABLE'; authentication = 'ON_INSTALL' }; category = 'Developer Tools' }) }
  # Claude clones git-subdir sources shallowly, which the dumb http server refuses; it accepts a file:// URL with no host.
  $cl = [ordered]@{ name = 'd0'; owner = @{ name = 'MemBaton test' }; plugins = @([ordered]@{ name = 'membaton'; description = 'MemBaton D0 test'; source = [ordered]@{ source = 'git-subdir'; url = ('file:///' + ($D0Git.plugin -replace '\\', '/')); path = 'plugin/claude'; ref = $Ref; sha = $Rev } }) }
  New-Item -ItemType Directory -Force -Path (Join-Path $D0Git.market '.agents\plugins'), (Join-Path $D0Git.market '.claude-plugin') | Out-Null
  D0Save $cx (Join-Path $D0Git.market '.agents\plugins\marketplace.json')
  D0Save $cl (Join-Path $D0Git.market '.claude-plugin\marketplace.json')
  D0G $D0Git.market add -A
  D0G $D0Git.market commit -q --allow-empty -m "$Ref $Rev"
  D0G $D0Git.market update-server-info
}
