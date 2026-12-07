# MemBaton installer (0003 spec section 3a), a release asset: irm https://github.com/wotjr1649/membaton/releases/latest/download/install.ps1 | iex
# Windows PowerShell or pwsh, in a normal (not elevated) console; the release build fills in the version and SHA-256 below.
# It installs or keeps membaton.exe in %LOCALAPPDATA%\membaton\bin and runs `membaton setup` in this console, or
# `membaton update` when the setup record exists. It never sets MEMBATON_YES: setup's plan is the user's to accept. Through iex it takes no parameters and never calls exit (that would close the user's console):
# $LASTEXITCODE is setup's or update's exit code, 1 on a failure before them.
# Test-only, run as a file: -Source <file> replaces the download, -InstallDir replaces the install folder and its Known
# Folder check, -Home replaces ~/.membaton for the setup record, -Elevated yes|no replaces the console's elevation.
& {
  param([string]$Source, [string]$InstallDir, [Alias('Home')][string]$HomeDir, [string]$Elevated)
  # this block's own scope: no preference or variable reaches the user's session
  $ErrorActionPreference = 'Stop'
  $asFile = [bool]$PSCommandPath  # empty for a block that came through iex
  if (-not $asFile) { $Source = $InstallDir = $HomeDir = $Elevated = '' }
  $version = '__VERSION__'
  $sha256 = '__SHA256__'
  $repo = 'wotjr1649/membaton'
  function Quiet([string]$exe) {
    # native stderr under 'Stop' would be a terminating error in Windows PowerShell
    $ErrorActionPreference = 'Continue'
    $out = & $exe @args 2>&1 | Out-String
    @{ code = $LASTEXITCODE; out = $out.Trim() }
  }
  # True only for a PE32+ x86-64 image, from the first 4 KB: Windows shows a modal dialog for a non-PE file that starts with "MZ".
  function Test-Pe64([string]$path) {
    try { $fs = [IO.File]::OpenRead($path); try { $b = New-Object byte[] 4096; $n = $fs.Read($b, 0, 4096) } finally { $fs.Dispose() } } catch { return $false }
    if ($n -lt 64 -or $b[0] -ne 0x4D -or $b[1] -ne 0x5A) { return $false }
    $o = [BitConverter]::ToInt32($b, 0x3C)
    if ($o -lt 0 -or $o + 6 -gt $n) { return $false }
    return ($b[$o] -eq 0x50 -and $b[$o + 1] -eq 0x45 -and $b[$o + 2] -eq 0 -and $b[$o + 3] -eq 0 -and [BitConverter]::ToUInt16($b, $o + 4) -eq 0x8664)
  }
  $code = 1
  $tmp = $null
  try {
    if ($Elevated) { $admin = $Elevated -eq 'yes' } else {
      $admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    }
    if ($admin) { throw 'refused: run it from a PowerShell without administrator rights' }
    if ($InstallDir) { $dir = $InstallDir } else {
      $la = "$env:LOCALAPPDATA".TrimEnd('\')
      $kf = [Environment]::GetFolderPath('LocalApplicationData').TrimEnd('\')
      if (-not $la -or $la -ne $kf) { throw "LOCALAPPDATA ($la) differs from the Known Folder ($kf)" }
      $dir = Join-Path $la 'membaton\bin'
    }
    if ($HomeDir) { $memHome = $HomeDir } else { $memHome = Join-Path ([Environment]::GetFolderPath('UserProfile')) '.membaton' }
    $done = Test-Path -LiteralPath (Join-Path $memHome 'state\setup.json')
    $exe = Join-Path $dir 'membaton.exe'
    $installed = $null
    $hadExe = Test-Path -LiteralPath $exe
    if ($hadExe -and (Test-Pe64 $exe)) {  # a non-PE64 exe counts as unreadable: the older-exe path
      try { if ((Quiet $exe --version).out -cmatch '^membaton ([0-9]+\.[0-9]+\.[0-9]+)$') { $installed = [version]$Matches[1] } } catch {}
    }
    $run = $exe
    if ($installed -and $installed -ge [version]$version) {
      Write-Host "Kept the installed MemBaton $installed in $dir."
    } else {
      [IO.Directory]::CreateDirectory($dir) | Out-Null
      foreach ($f in Get-ChildItem -LiteralPath $dir -File -Filter 'membaton.*.download') {
        if ($f.LastWriteTimeUtc -lt [DateTime]::UtcNow.AddHours(-1)) { Remove-Item -LiteralPath $f.FullName -Force -ErrorAction SilentlyContinue }
      }
      $tmp = Join-Path $dir "membaton.$PID.download"
      if ($Source) { [IO.File]::Copy($Source, $tmp, $true) } else {
        Write-Host "Downloading MemBaton $version ..."
        & "$env:SystemRoot\System32\curl.exe" -# -fL --proto =https --proto-redir =https --max-filesize 64M --max-time 300 -o $tmp "https://github.com/$repo/releases/download/v$version/membaton.exe"
        if ($LASTEXITCODE -ne 0) { throw "the download failed (curl exit code $LASTEXITCODE)" }
      }
      $fs = [IO.File]::OpenRead($tmp)
      try { $h = -join ([Security.Cryptography.SHA256]::Create().ComputeHash($fs) | ForEach-Object { $_.ToString('x2') }) } finally { $fs.Dispose() }
      if ($h -cne $sha256) { throw 'the downloaded file does not match the SHA-256 of this installer' }
      $gh = Get-Command gh -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
      if ($gh -and (Quiet $gh.Source auth status).code -eq 0) {
        $v = Quiet $gh.Source attestation verify $tmp -R $repo --signer-workflow "$repo/.github/workflows/release.yml" --source-ref refs/heads/main
        if ($v.code -ne 0) { throw "gh attestation verify failed: $($v.out)" }
        Write-Host 'The build attestation was verified with gh.'
      } else {
        Write-Host 'The build attestation check was skipped: gh is not installed or not signed in (gh auth status). The SHA-256 matched.'
      }
      if ($hadExe) {
        # an older (or unreadable) exe: setup or update runs from the download and its swap replaces the exe
        $run = $tmp
        Write-Host "Running $(if ($done) { 'update' } else { 'setup' }) from the verified MemBaton $version; it replaces the installed one."
      } else {
        try {
          [IO.File]::Move($tmp, $exe)  # never overwrites
          $tmp = $null
          Write-Host "MemBaton $version was installed in $dir."
        } catch {
          # an exe placed meanwhile by another session is used; finally deletes the download
          if (-not (Test-Path -LiteralPath $exe)) { throw }
          Write-Host 'Another session installed MemBaton meanwhile; setup runs from it.'
        }
      }
    }
    if (-not (Test-Pe64 $run)) { throw "$run is not a 64-bit Windows program; delete it and run the installer again" }
    # with the setup record it hands over to update (U55): the download's over an older exe, else the installed exe's
    $verb = if ($done) { 'update' } else { 'setup' }
    if ($done) { Write-Host "MemBaton is set up; running its update from $run." }
    # Process, not &: the download has no .exe extension, and Start-Process -Wait would also wait for the daemon it starts
    $psi = New-Object Diagnostics.ProcessStartInfo $run
    $psi.Arguments = $verb
    $psi.UseShellExecute = $false
    $p = [Diagnostics.Process]::Start($psi)
    $p.WaitForExit()
    $code = $p.ExitCode
  } catch {
    Write-Host "MemBaton could not be installed: $($_.Exception.Message)"
  } finally {
    if ($tmp) { Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue }
  }
  if ($asFile) { exit $code }
  $global:LASTEXITCODE = $code
} @args
