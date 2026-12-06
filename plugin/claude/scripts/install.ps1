# MemBaton bootstrap (0003 spec section 3), run by the session-start hook while membaton.exe is missing.
# Windows PowerShell. Prints one JSON systemMessage when it installs or fails, never starts the exe, always exits 0.
# Test-only: -Source <file> replaces the download, -InstallDir replaces the install folder and its Known Folder check.
param([string]$Source, [string]$InstallDir)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false
function Say([string]$text) { [Console]::Out.Write((ConvertTo-Json @{ systemMessage = $text } -Compress)) }
$tmp = $null
$exe = $null
try {
  if ($InstallDir) { $dir = $InstallDir } else {
    $la = "$env:LOCALAPPDATA".TrimEnd('\')
    $kf = [Environment]::GetFolderPath('LocalApplicationData').TrimEnd('\')
    if (-not $la -or $la -ne $kf) { throw "LOCALAPPDATA ($la) differs from the Known Folder ($kf)" }
    $dir = Join-Path $la 'membaton\bin'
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
  $tmp = Join-Path $dir "membaton.$PID.download"
  if ($Source) { [IO.File]::Copy($Source, $tmp, $true) } else {
    & "$env:SystemRoot\System32\curl.exe" -s -fL --proto =https --proto-redir =https --max-time 7 -o $tmp $r.url
    if ($LASTEXITCODE -ne 0) { throw "the download failed (curl exit code $LASTEXITCODE)" }
  }
  # .NET rather than Get-FileHash: a PSModulePath inherited from pwsh 7 hides that script-module function from Windows PowerShell.
  $fs = [IO.File]::OpenRead($tmp)
  try { $h = -join ([Security.Cryptography.SHA256]::Create().ComputeHash($fs) | ForEach-Object { $_.ToString('x2') }) } finally { $fs.Dispose() }
  if ($h -cne $r.sha256) { throw 'the downloaded file does not match the SHA-256 in release.json' }
  [IO.File]::Move($tmp, $exe)  # never overwrites
  $tmp = $null
  Say "MemBaton $v was installed in %LOCALAPPDATA%\membaton\bin and starts with your next session; run ``membaton.exe setup`` there to finish."
} catch {
  if ($tmp) { Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue }
  if (-not ($exe -and (Test-Path -LiteralPath $exe))) {  # an exe placed by a racing session counts as installed
    Say "MemBaton could not be installed ($($_.Exception.Message)); it tries again at the next session start."
  }
}
exit 0
