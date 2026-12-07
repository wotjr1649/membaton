# MemBaton bootstrap (0003 spec sections 3 and 3a), run by the session-start hook while membaton.exe is missing.
# Windows PowerShell. Prints one JSON systemMessage, never starts the exe, always exits 0. Without the setup record
# (~/.membaton/state/setup.json) it opens one normal console window running this script with -Window, which installs
# the exe and runs `membaton setup` there (curl's progress bar shown, an exe placed meanwhile by another session used); at
# most 3 windows, one per 24 hours (markers setup-window-<n>), none elevated.
# Test-only: -Source <file> replaces the download, -InstallDir replaces the install folder and its Known Folder check,
# -Home replaces ~/.membaton for the setup record, -Elevated yes|no replaces the host's elevation, -DryWindow writes the window's
# Start-Process command to standard error instead of starting it.
param([string]$Source, [string]$InstallDir, [Alias('Home')][string]$HomeDir, [switch]$Window, [string]$Elevated, [switch]$DryWindow)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false
function Say([string]$text) { [Console]::Out.Write((ConvertTo-Json @{ systemMessage = $text } -Compress)) }
$irm = 'MemBaton is not set up; run `irm https://github.com/wotjr1649/membaton/releases/latest/download/install.ps1 | iex` in a normal PowerShell.'
$day = 86400000

# Downloads (or copies -Source) to membaton.<pid>.download, checks it against release.json and moves it in without overwriting.
# $curlArgs: the silent download's or the window's (progress bar, the upgrader's limits).
function Install-Exe($r, [string]$dir, [string]$exe, [string[]]$curlArgs) {
  $script:tmp = Join-Path $dir "membaton.$PID.download"
  if ($Source) { [IO.File]::Copy($Source, $script:tmp, $true) } else {
    & "$env:SystemRoot\System32\curl.exe" @curlArgs -fL --proto =https --proto-redir =https -o $script:tmp $r.url
    if ($LASTEXITCODE -ne 0) { throw "the download failed (curl exit code $LASTEXITCODE)" }
  }
  # .NET rather than Get-FileHash: a PSModulePath inherited from pwsh 7 hides that script-module function from Windows PowerShell.
  $fs = [IO.File]::OpenRead($script:tmp)
  try { $h = -join ([Security.Cryptography.SHA256]::Create().ComputeHash($fs) | ForEach-Object { $_.ToString('x2') }) } finally { $fs.Dispose() }
  if ($h -cne $r.sha256) { throw 'the downloaded file does not match the SHA-256 in release.json' }
  [IO.File]::Move($script:tmp, $exe)  # never overwrites
  $script:tmp = $null
}

# True only for a PE32+ x86-64 image, from the first 4 KB: Windows shows a modal dialog for a non-PE file that starts with "MZ".
function Test-Pe64([string]$path) {
  try { $fs = [IO.File]::OpenRead($path); try { $b = New-Object byte[] 4096; $n = $fs.Read($b, 0, 4096) } finally { $fs.Dispose() } } catch { return $false }
  if ($n -lt 64 -or $b[0] -ne 0x4D -or $b[1] -ne 0x5A) { return $false }
  $o = [BitConverter]::ToInt32($b, 0x3C)
  if ($o -lt 0 -or $o + 6 -gt $n) { return $false }
  return ($b[$o] -eq 0x50 -and $b[$o + 1] -eq 0x45 -and $b[$o + 2] -eq 0 -and $b[$o + 3] -eq 0 -and [BitConverter]::ToUInt16($b, $o + 4) -eq 0x8664)
}

# The time a marker holds (Unix ms); its file time while a racing session has not written it yet. A marker being written
# reads as $now, and a file time after $now is $now: a racing session's fresh marker must read as "within 24 hours",
# never as a future time, which counts as expired.
function Marker-Time([string]$path, [long]$now) {
  $t = 0L
  try { $text = [IO.File]::ReadAllText($path) } catch { return $now }  # being written
  if ([long]::TryParse($text.Trim(), [ref]$t)) { return $t }
  return [Math]::Min($now, ([DateTimeOffset](Get-Item -LiteralPath $path).LastWriteTimeUtc).ToUnixTimeMilliseconds())
}

# 'opened', 'wait' (within 24 hours of the last window, or another session took this one), 'limit' (3 opened) or 'failed'.
function Open-Window([string]$dir) {
  for ($n = 1; $n -le 3; $n++) {
    # read now, not at this run's start: a session that started later may already have written its marker
    $now = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    $m = Join-Path $dir "setup-window-$n"
    if (Test-Path -LiteralPath $m) { continue }
    if ($n -gt 1) {
      $t = Marker-Time (Join-Path $dir "setup-window-$($n - 1)") $now
      if ($t -le $now -and $now - $t -lt $day) { return 'wait' }  # a future time counts as expired
    }
    try { $f = [IO.File]::Open($m, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write) } catch { return 'wait' }
    try { $b = [Text.Encoding]::ASCII.GetBytes("$now"); $f.Write($b, 0, $b.Length) } finally { $f.Dispose() }
    $ps = "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe"
    $a = "-NoExit -NoLogo -NoProfile -ExecutionPolicy Bypass -File ""$PSCommandPath"" -Window"
    foreach ($p in @(@('Source', $Source), @('InstallDir', $InstallDir), @('Home', $HomeDir))) {
      if ($p[1]) { $a += " -$($p[0]) ""$($p[1])""" }
    }
    if ($DryWindow) { [Console]::Error.WriteLine("Start-Process -FilePath ""$ps"" -ArgumentList '$a'"); return 'opened' }
    try { Start-Process -FilePath $ps -ArgumentList $a; return 'opened' } catch { return 'failed' }
  }
  return 'limit'
}

$tmp = $null
$exe = $null
$opened = $null
$again = $null
try {
  if ($InstallDir) { $dir = $InstallDir } else {
    $la = "$env:LOCALAPPDATA".TrimEnd('\')
    $kf = [Environment]::GetFolderPath('LocalApplicationData').TrimEnd('\')
    if (-not $la -or $la -ne $kf) { throw "LOCALAPPDATA ($la) differs from the Known Folder ($kf)" }
    $dir = Join-Path $la 'membaton\bin'
  }
  if ($HomeDir) { $memHome = $HomeDir } else { $memHome = Join-Path ([Environment]::GetFolderPath('UserProfile')) '.membaton' }
  $record = Join-Path $memHome 'state\setup.json'
  if ($Window) {
    # the windows left after this one: 3 less the markers
    $left = [Math]::Max(0, 3 - @(Get-ChildItem -LiteralPath $dir -File -Filter 'setup-window-*' -ErrorAction SilentlyContinue).Count)
    if ($left) { $again = "If setup does not finish, a later session start opens this window again, at most $left more time(s), one per 24 hours." } else { $again = 'No setup window opens after this one.' }
    $again += " You can also run ``irm https://github.com/wotjr1649/membaton/releases/latest/download/install.ps1 | iex`` in a normal PowerShell."
    Write-Host 'MemBaton is not set up yet; a MemBaton plugin opened this window to set it up.'
    Write-Host 'It installs membaton.exe and shows a plan: Enter to proceed, c to choose, q to cancel.'
    Write-Host $again
  }
  $rel = Get-Item -LiteralPath (Join-Path $PSScriptRoot '..\release.json')
  if ($rel.Length -gt 4096) { throw 'release.json is over 4 KB' }
  $r = [IO.File]::ReadAllText($rel.FullName) | ConvertFrom-Json
  $v = [string]$r.version
  if ($v -cnotmatch '^[0-9]+\.[0-9]+\.[0-9]+$') { throw 'release.json has an invalid version' }
  if (-not ($r.api -is [int] -or $r.api -is [long]) -or $r.api -lt 1) { throw 'release.json has an invalid api' }
  if ([string]$r.sha256 -cnotmatch '^[0-9a-f]{64}$') { throw 'release.json has an invalid sha256' }
  if ([string]$r.url -cne "https://github.com/wotjr1649/membaton/releases/download/v$v/membaton.exe") { throw 'release.json has a url not built from its version' }
  $exe = Join-Path $dir 'membaton.exe'
  if ($Window) {
    # the setup window: human text, no exit, so -NoExit keeps it open
    try {
      if (-not (Test-Path -LiteralPath $exe)) {
        [IO.Directory]::CreateDirectory($dir) | Out-Null
        Write-Host "Installing MemBaton $v ..."
        try {
          Install-Exe $r $dir $exe @('-#', '--max-filesize', '64M', '--max-time', '300')
          Write-Host "MemBaton $v was installed in $dir."
        } catch {
          if (-not (Test-Path -LiteralPath $exe)) { throw }
          if ($tmp) { Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue; $tmp = $null }
          Write-Host 'Another session installed MemBaton meanwhile; setup runs from it.'
        }
      }
      if (-not (Test-Pe64 $exe)) { throw "$exe is not a 64-bit Windows program; delete it and run the installer again" }
      & $exe setup
      $code = $LASTEXITCODE
      if ($code -eq 0) { Write-Host 'Setup finished. You can close this window.' } else { Write-Host "Setup did not finish (exit code $code)." }
      if (-not (Test-Path -LiteralPath $record)) { Write-Host $again }  # the windows left matter only while the record is missing
    } catch {
      if ($tmp) { Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue }
      Write-Host "MemBaton could not be installed ($($_.Exception.Message)); it tries again at the next session start."
      Write-Host $again
    }
    return
  }
  if (Test-Path -LiteralPath $exe) { exit 0 }
  [IO.Directory]::CreateDirectory($dir) | Out-Null
  $now = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
  foreach ($f in Get-ChildItem -LiteralPath $dir -File) {
    if ($f.Name -cmatch '^membaton\.old-([0-9]{1,15})\.exe$') {
      $age = $now - [long]$Matches[1]
      if ($age -ge 0 -and $age -lt 3600000) { exit 0 }  # a swap is under way
    } elseif ($f.Name -like 'membaton.*.download' -and $f.LastWriteTimeUtc -lt [DateTime]::UtcNow.AddHours(-1)) {
      Remove-Item -LiteralPath $f.FullName -Force -ErrorAction SilentlyContinue
    }
  }
  if (-not (Test-Path -LiteralPath $record)) {
    if ($Elevated) { $admin = $Elevated -eq 'yes' } else {
      $admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    }
    if ($admin) { $opened = 'limit' } else { $opened = Open-Window $dir }
  }
  if ($opened -eq 'opened') {
    Say 'MemBaton setup opened in a new window; finish it there.'
    exit 0
  }
  Install-Exe $r $dir $exe @('-s', '--max-time', '7')
  if ($opened -eq 'limit') { Say $irm } else {
    Say "MemBaton $v was installed in $dir and starts with your next session; to finish setup, in PowerShell: ``& ""$exe"" setup``"
  }
} catch {
  if ($tmp) { Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue }
  if ($Window) {
    Write-Host "MemBaton could not be installed ($($_.Exception.Message)); it tries again at the next session start."
    if ($again) { Write-Host $again }
    return
  }
  if (-not ($exe -and (Test-Path -LiteralPath $exe))) {  # an exe placed by a racing session counts as installed
    if ($opened -eq 'limit') { Say $irm } else {
      Say "MemBaton could not be installed ($($_.Exception.Message)); it tries again at the next session start."
    }
  }
}
exit 0
