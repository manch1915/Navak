param(
  [Parameter(Mandatory)][ValidateSet('navak','monitor','opencodexui','navak-window-only','fixture')][string]$Product,
  [Parameter(Mandatory)][string]$Executable,
  [Parameter(Mandatory)][string]$Output,
  [ValidateRange(1,12)][int]$Trials=6,
  [string]$ReadyMarker,
  [string]$CodexBin,
  [switch]$AfterOpenCodexStart,
  [switch]$WebViewBreakawayControl,
  [switch]$PrivateWebViewControl
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3
if (![Environment]::Is64BitProcess) { throw 'Use x64 Windows PowerShell or pwsh.' }
$exe = Get-Item -LiteralPath $Executable
$outputDir = [IO.Path]::GetFullPath($Output)
if (Test-Path -LiteralPath $outputDir) { throw 'Each series needs a new output directory.' }
$expectedExe = @{navak='navak-app.exe'; 'navak-window-only'='navak-app.exe'; monitor='codex-monitor.exe'; opencodexui='OpenCodexUI.exe'; fixture='Fixture.exe'}
$expectedTitle = @{navak='Navak'; 'navak-window-only'='Navak'; monitor='Codex Monitor'; opencodexui='OpenCodexUI'; fixture='Navak benchmark fixture'}
if ($exe.Name -ne $expectedExe[$Product]) { throw 'Unexpected executable name.' }
$hosted = $env:GITHUB_ACTIONS -eq 'true' -and $env:RUNNER_ENVIRONMENT -eq 'github-hosted' -and $env:RUNNER_OS -eq 'Windows'
if ($AfterOpenCodexStart -and (!$hosted -or $Product -ne 'opencodexui' -or $Trials -ne 1 -or $ReadyMarker)) {
  throw 'Post-Start workspace capture requires one OpenCodexUI trial on a disposable runner.'
}
if($WebViewBreakawayControl -and (!$hosted -or $Product -ne 'monitor' -or $Trials -ne 1 -or $ReadyMarker -or $env:NAVAK_BENCH_RUNNER_DESKTOP -ne 'input')){throw 'The unmeasured WebView control requires a dedicated interactive runner.'}
if($PrivateWebViewControl -and (!$hosted -or $Product -ne 'monitor' -or $Trials -ne 1 -or $ReadyMarker -or $env:NAVAK_BENCH_RUNNER_DESKTOP -eq 'input')){throw 'The private WebView control requires a private desktop on a disposable runner.'}
if ($Product -in 'navak','monitor','opencodexui' -and !$hosted) {
  throw 'Full clients require a disposable Windows hosted runner with its own Windows account.'
}
if ($Product -eq 'navak' -and !(Test-Path (Join-Path $exe.DirectoryName 'navak-engine.exe'))) { throw 'Missing Navak engine.' }
if (!('DesktopBench' -as [type])) {Add-Type -Path (Join-Path $PSScriptRoot 'DesktopBench.cs')}
Add-Type -AssemblyName System.Drawing
[void][IO.Directory]::CreateDirectory($outputDir)
$synthetic = [IO.Directory]::CreateDirectory((Join-Path $outputDir 'profile')).FullName
$child = @{}
foreach($key in 'SystemRoot','WINDIR','SystemDrive','ComSpec','ProgramFiles','ProgramFiles(x86)','ProgramW6432','ProgramData','ALLUSERSPROFILE','PROCESSOR_ARCHITECTURE','NUMBER_OF_PROCESSORS','OS','PATHEXT') {
  $value = [Environment]::GetEnvironmentVariable($key)
  if ($value) { $child[$key] = $value }
}
foreach ($key in 'USERPROFILE','APPDATA','LOCALAPPDATA','TEMP','NAVAK_HOME','CODEX_HOME','CLAUDE_CONFIG_DIR','WEBVIEW2_USER_DATA_FOLDER') {
  $child[$key] = [IO.Directory]::CreateDirectory((Join-Path $synthetic $key)).FullName
}
$child.HOME = $child.USERPROFILE
if($Product -eq 'monitor' -and $hosted -and $env:NAVAK_BENCH_WEBVIEW2_RUNTIME) {
  $child.WEBVIEW2_BROWSER_EXECUTABLE_FOLDER=$env:NAVAK_BENCH_WEBVIEW2_RUNTIME
}
$child.HOMEDRIVE = [IO.Path]::GetPathRoot($child.USERPROFILE).TrimEnd('\')
$child.HOMEPATH = $child.USERPROFILE.Substring($child.HOMEDRIVE.Length)
$child.TMP = $child.TEMP
$child.PATH = "$env:SystemRoot\System32;$env:SystemRoot"
$child.GIT_CONFIG_NOSYSTEM='1'
$child.GIT_CONFIG_GLOBAL='NUL'
$child.NAVAK_CLAUDE = Join-Path $synthetic 'unavailable-claude.exe'
$child.NAVAK_CODEX = Join-Path $synthetic 'unavailable-codex.exe'
if ($CodexBin) {
  if (!$hosted) { throw 'Use the common agent dependency only on a disposable hosted runner.' }
  $cli = Get-Item -LiteralPath $CodexBin
  if ($cli.Name -cne 'codex.exe') { throw 'Expected the standalone Codex CLI.' }
  $gitPath = (Get-Command git.exe -CommandType Application | Select-Object -First 1).Source
  $child.PATH = "$($cli.DirectoryName);$(Split-Path -Parent $gitPath);$($child.PATH)"
  $child.NAVAK_CODEX = $cli.FullName
}
$child.NAVAK_PIPE = '\\.\pipe\navak-bench-' + [Guid]::NewGuid().ToString('N')
$working = [IO.Directory]::CreateDirectory((Join-Path $outputDir 'empty-workspace')).FullName
$argsText=''
if ($Product -eq 'navak-window-only') { $argsText='--offscreen --no-engine-start'; $child.NAVAK_TEST_OFFSCREEN='1' }
if ($Product -eq 'opencodexui') { $argsText=('--user-data-dir="' + $child.LOCALAPPDATA + '\Electron"') }
$block = [string[]]@($child.GetEnumerator() | ForEach-Object { $_.Key + '=' + $_.Value })
$machine = Get-CimInstance Win32_ComputerSystem
$os = Get-CimInstance Win32_OperatingSystem
$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
$envInfo = [ordered]@{os=$os.Caption;build=$os.BuildNumber;ramBytes=$machine.TotalPhysicalMemory;cpu=$cpu.Name;threads=$machine.NumberOfLogicalProcessors;gpu=@(Get-CimInstance Win32_VideoController | Select-Object Name,DriverVersion);runnerImage=$env:ImageVersion;hosted=$hosted;sha256=(Get-FileHash $exe.FullName).Hash;product=$Product;utc=[datetime]::UtcNow.ToString('o')}
$envInfo.locale=(Get-UICulture).Name
$envInfo.desktop=if($env:NAVAK_BENCH_RUNNER_DESKTOP -eq 'input'){'disposable-runner-input'}else{'non-input-private'}
$envInfo.job=if($WebViewBreakawayControl){'unmeasured-explicit-breakaway-control'}else{'strict-whole-tree'}
if ($CodexBin) { $envInfo.commonCodexSha256 = (Get-FileHash -LiteralPath $CodexBin).Hash; $envInfo.commonGitVersion = (Get-Item -LiteralPath $gitPath).VersionInfo.ProductVersion }
$envInfo.monitorWidth=[DesktopBench]::GetSystemMetrics(0); $envInfo.monitorHeight=[DesktopBench]::GetSystemMetrics(1); $envInfo.systemDpi=[DesktopBench]::GetDpiForSystem()
$envInfo | ConvertTo-Json -Depth 6 | Set-Content -Encoding utf8 (Join-Path $outputDir 'environment.json')
function Get-Frame($bench) {
  $size=$bench.Dimensions()
  if ($size[0] -le 0 -or $size[1] -le 0 -or $size[0] -gt 8192 -or $size[1] -gt 8192) { throw 'Invalid window rectangle.' }
  $bitmap=New-Object Drawing.Bitmap $size[0],$size[1]
  try {
    $gfx=[Drawing.Graphics]::FromImage($bitmap)
    try {
      $dc=$gfx.GetHdc()
      try { if (!$bench.Capture($dc)) { throw 'PrintWindow failed.' } }
      finally { $gfx.ReleaseHdc($dc) }
    } finally { $gfx.Dispose() }
    return $bitmap
  } catch { $bitmap.Dispose(); throw }
}
function Read-Marker($file) {
  $config=Get-Content -LiteralPath $file -Raw | ConvertFrom-Json
  if ($config.product -ne $Product -or !$config.control) {throw 'Marker must identify this product and its actionable control.'}
  $imagePath=Join-Path (Split-Path -Parent (Resolve-Path $file).Path) $config.frame
  $bitmap=[Drawing.Bitmap]::new($imagePath)
  try {
    $points=@(for($y=[int]$config.y;$y -lt $config.y+$config.height-2;$y+=2) {
      for($x=[int]$config.x;$x -lt $config.x+$config.width-2;$x+=2) {
        $a=$bitmap.GetPixel($x,$y); $b=$bitmap.GetPixel($x+2,$y+2)
        if ([Math]::Max([Math]::Abs([int]$a.R-$b.R),[Math]::Max([Math]::Abs([int]$a.G-$b.G),[Math]::Abs([int]$a.B-$b.B))) -ge 48) {
          [pscustomobject]@{x=$x;y=$y;color=$a}
        }
      }
    })
    if ($points.Count -lt 25) {throw 'Reference region has too few text or icon edges.'}
    return @{points=$points;control=$config.control;width=$bitmap.Width;height=$bitmap.Height;sha=(Get-FileHash $imagePath).Hash}
  } finally { $bitmap.Dispose() }
}
function Wait-Marker($bench,$marker) {
  $lastDifferent=$null
  $deadline=$bench.Now+15000
  while($bench.Now -lt $deadline) {
    $frame=Get-Frame $bench
    try {
      if ($frame.Width -ne $marker.width -or $frame.Height -ne $marker.height) {throw 'Reference and target frame geometry differ.'}
      $matching=0
      foreach ($p in $marker.points) {
        $a=$frame.GetPixel($p.x,$p.y); $b=$p.color
        if (([Math]::Abs([int]$a.R-$b.R) -le 16) -and ([Math]::Abs([int]$a.G-$b.G) -le 16) -and ([Math]::Abs([int]$a.B-$b.B) -le 16)) {$matching++}
      }
      if ($matching/$marker.points.Count -ge 0.95) {return @{at=$bench.Now;lastDifferent=$lastDifferent}}
    } finally { $frame.Dispose() }
    $lastDifferent=$bench.Now
    [Threading.Thread]::Sleep(50)
  }
  throw 'Actionable control marker did not appear.'
}
function Assert-ExpectedProcesses($rows) {
  if (@($rows | Where-Object { $_.name -match '^claude(\.exe)?$' }).Count) { throw 'Unexpected Claude process.' }
  if ($Product -eq 'navak' -and 'navak-engine.exe' -notin $rows.name) { throw 'Engine missing from measured tree.' }
  if ($Product -eq 'navak-window-only' -and @($rows | Where-Object name -eq 'navak-engine.exe').Count) { throw 'Unexpected engine.' }
  if ($Product -eq 'fixture' -and @($rows | Where-Object name -eq 'Fixture.exe').Count -ne 2) { throw 'Fixture child accounting failed.' }
  if ($Product -eq 'monitor' -and @($rows | Where-Object name -eq 'msedgewebview2.exe').Count -lt 2) { throw 'Missing WebView2 process group.' }
  if ($Product -eq 'opencodexui' -and @($rows | Where-Object name -eq 'OpenCodexUI.exe').Count -lt 2) { throw 'Missing Electron process group.' }
}
function Save-Roles($bench,$rows) {
  # Read command lines only for tracked PIDs. Retain only Chromium role switches.
  $roles=@(foreach ($row in $rows) {
    $info=Get-CimInstance Win32_Process -Filter ("ProcessId=" + $row.pid)
    $role=if ($info.CommandLine -match '(?:^|\s)--type=(?:"([^"]+)"|([^\s"]+))') { $Matches[1]+$Matches[2] } else { '' }
    $version=if($info.ExecutablePath){[Diagnostics.FileVersionInfo]::GetVersionInfo($info.ExecutablePath).FileVersion}else{$null}
    [pscustomobject]@{pid=$row.pid; name=$row.name; parentPid=$info.ParentProcessId; role=$role;fileVersion=$version}
  })
  if ($Product -in 'monitor','opencodexui' -and 'renderer' -notin $roles.role) { throw 'No renderer present in measured process tree.' }
  return $roles
}
function Get-OutsideCandidates {
  @(Get-Process -ErrorAction Stop | Where-Object { $_.ProcessName -match '^(msedgewebview2|OpenCodexUI|codex[-_].*|codex|navak[-_].*|conhost|OpenConsole|claude|node|crashpad_handler)$' } | ForEach-Object Id)
}
function Get-WebViewEvidence($bench,$before,$profile) {
  $members=@($bench.Pids())
  $runtime=if($env:NAVAK_BENCH_WEBVIEW2_RUNTIME){Join-Path $env:NAVAK_BENCH_WEBVIEW2_RUNTIME 'msedgewebview2.exe'}else{''}
  $escaped=[regex]::Escape($profile)
  $pattern='(?:^|\s)(?:"--user-data-dir='+$escaped+'"|--user-data-dir="'+$escaped+'"|--user-data-dir='+$escaped+'|--user-data-dir\s+"'+$escaped+'")(?=\s|$)'
  $all=@(Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'")
  $owned=@{}; $found=@()
  # Parents precede children; a PID from before launch, different runtime or
  # older than its claimed parent cannot attach an unrelated browser tree.
  foreach($p in @($all|Sort-Object CreationDate,ProcessId)) {
    if($p.ProcessId -in $before){continue}
    $jobMember=$p.ProcessId -in $members
    $parent=$owned[[string]$p.ParentProcessId]
    $matched=$runtime -and $p.ExecutablePath -ieq $runtime -and $p.CommandLine -match $pattern
    $descendant=$runtime -and $p.ExecutablePath -ieq $runtime -and $null -ne $parent -and $p.CreationDate -ge $parent
    if(!$jobMember -and !$matched -and !$descendant){continue}
    if($matched -or $descendant){$owned[[string]$p.ProcessId]=$p.CreationDate}
    $reason=if($jobMember){'job'}elseif($matched){'verified-release-image-and-isolated-user-data-dir'}else{'descendant-of-isolated-user-data-dir'}
    $role=if($p.CommandLine -match '(?:^|\s)--type=(?:"([^"]+)"|([^\s"]+))'){$Matches[1]+$Matches[2]}else{'browser'}
    $found+=@{pid=$p.ProcessId;parentPid=$p.ParentProcessId;role=$role;inJob=$jobMember;attribution=$reason;creationUtc=$p.CreationDate.ToUniversalTime().ToString('o')}
  }
  return $found
}
$previousClean=$true
if ($AfterOpenCodexStart) {
  # UI Automation runs only in this preparation process. The measured process starts
  # subsequently, with the ordinary executable and arguments and without an observer attached.
  & (Join-Path $PSScriptRoot 'setup-opencodexui-workspace.ps1') -Executable $exe.FullName -ArgsText $argsText -Working $working -Block $block -Output $outputDir -SettingsFile (Join-Path $child.LOCALAPPDATA 'Electron/settings.json')
}
$marker=if($ReadyMarker){Read-Marker $ReadyMarker}else{$null}
for ($trial=1; $trial -le $Trials; $trial++) {
  if (!$previousClean) {
    @{product=$Product;trial=$trial;phase='relaunch';status='skipped';mode='idle';samples=@();reason='Previous main process stayed alive after WM_CLOSE. Warm relaunch is unavailable.'} | ConvertTo-Json | Set-Content -Encoding utf8 (Join-Path $outputDir "trial-$trial.json")
    continue
  }
  $bench=[DesktopBench]::new([bool]$WebViewBreakawayControl)
  $record=[ordered]@{product=$Product;trial=$trial;phase=if($trial -eq 1){'first-profile-launch'}else{'relaunch'};visibleMs=$null;responsiveMs=$null;functionalReadyMs=$null;samples=@();roles=@();status='started'}
  try {
    $before=if($hosted){@(Get-OutsideCandidates)}else{@()}
    $bench.Launch($exe.FullName,$argsText,$working,$block)
    $bench.Observe($expectedTitle[$Product],60000)
    $record.visibleMs=$bench.VisibleMs; $record.responsiveMs=$bench.ResponsiveMs
    if ($AfterOpenCodexStart) {
      $record.phase='fresh-process-after-welcome-start'
      $record.visibleMs=$null; $record.responsiveMs=$null
    }
    $record.title=$bench.MainTitle; $record.windowClass=$bench.MainClass
    $record.workspaceState='needs-screenshot-review'
    $record.windowDimensions=$bench.Dimensions()
    $record.mode=if($marker){'control-appearance'}else{'idle'}
    if($WebViewBreakawayControl -or $PrivateWebViewControl) {
      $record.phase=if($WebViewBreakawayControl){'unmeasured-explicit-breakaway'}else{'unmeasured-private-desktop-strict-job'}
      $record.mode='diagnostic'; $record.visibleMs=$null; $record.responsiveMs=$null
      [Threading.Thread]::Sleep(30000)
      $record.windows=@($bench.FailureWindows()); $record.jobPids=@($bench.Pids())
      $record.webViewAttribution=@(Get-WebViewEvidence $bench $before $child.WEBVIEW2_USER_DATA_FOLDER)
      $frame=Get-Frame $bench
      try {$frame.Save((Join-Path $outputDir 'frame-control.png'),[Drawing.Imaging.ImageFormat]::Png)} finally {$frame.Dispose()}
      $record.cleanClose=$bench.CloseMain(); $record.status='diagnostic'
      continue
    }
    if ($marker) {
      $match=Wait-Marker $bench $marker
      $record.controlVisibleMs=$match.at; $record.lastDifferentMs=$match.lastDifferent; $record.control=$marker.control; $record.referenceSha256=$marker.sha
    }
    $offsets=if($Product -eq 'fixture') {1000,2000,3000} else {30000,35000,40000}
    foreach($offset in $offsets) {
      $remaining=$bench.ResponsiveMs+$offset-$bench.Now
      if ($remaining -gt 0) { [Threading.Thread]::Sleep([int]$remaining) }
      $t=$bench.Now
      $rows=@($bench.Memory())
      if (!$rows.Count -or !($rows | Where-Object { $_.privateWorkingSet -gt 0 })) { throw 'Private working set unavailable.' }
      Assert-ExpectedProcesses $rows
      $record.samples+= [pscustomobject]@{atMs=$t;endMs=$bench.Now;processes=$rows;privateWorkingSet=[int64]($rows|Measure-Object privateWorkingSet -Sum).Sum;privateCommit=[int64]($rows|Measure-Object privateCommit -Sum).Sum;workingSet=[int64]($rows|Measure-Object workingSet -Sum).Sum}
    }
    $record.roles=@(Save-Roles $bench $rows)
    if ($Product -eq 'fixture') {
      $probeChild=@($rows | Where-Object { $_.pid -ne $bench.RootPid -and $_.name -eq 'Fixture.exe' })[0]
      $counter=Get-CimInstance Win32_PerfRawData_PerfProc_Process -Filter ("IDProcess=" + $probeChild.pid)
      if (!$counter) {throw 'Independent Windows PerfProc counters missing for the fixture child.'}
      $record.perfProc=@{pid=$probeChild.pid;privateWorkingSet=[int64]$counter.WorkingSetPrivate;privateCommit=[int64]$counter.PrivateBytes;workingSet=[int64]$counter.WorkingSet}
      foreach($metric in 'privateWorkingSet','privateCommit','workingSet') {
        if ([Math]::Abs([double]$record.perfProc[$metric]-[double]$probeChild.$metric) -gt 2MB) {throw "Native and PerfProc $metric differ by over 2 MiB on the stable child."}
      }
    }
    if ($hosted) {
      $escaped=@(Get-OutsideCandidates | Where-Object {$_ -notin $before -and $_ -notin $rows.pid})
      if ($escaped.Count) {throw 'A relevant process started outside the captured tree. Discard and investigate this trial.'}
    }
    $frame=Get-Frame $bench
    try {$frame.Save((Join-Path $outputDir "frame-$trial.png"),[Drawing.Imaging.ImageFormat]::Png)} finally {$frame.Dispose()}
    $bench.CheckFocus()
    $record.cleanClose=$bench.CloseMain(); $previousClean=$record.cleanClose
    $closeClock = [Diagnostics.Stopwatch]::StartNew()
    $record.afterClose = @()
    $offsetsAfterClose = if ($Product -eq 'fixture') { 50, 100, 150 } else { 2000, 5000, 10000 }
    foreach ($offset in $offsetsAfterClose) {
      $remaining = $offset - $closeClock.ElapsedMilliseconds
      if ($remaining -gt 0) { [Threading.Thread]::Sleep([int]$remaining) }
      $snapshot = $null
      for ($attempt = 0; $attempt -lt 3 -and $null -eq $snapshot; $attempt++) {
        try {
          $residual = @($bench.Memory())
          $snapshot = [ordered]@{atMs=$closeClock.ElapsedMilliseconds;processes=$residual;privateWorkingSet=[int64]0;privateCommit=[int64]0;workingSet=[int64]0}
          foreach($processRow in $residual) {
            foreach($metric in 'privateWorkingSet','privateCommit','workingSet'){$snapshot[$metric]+=$processRow.$metric}
          }
        } catch {
          if ($attempt -eq 2) { $snapshot = @{atMs=$closeClock.ElapsedMilliseconds; error='No stable process set after close.'} }
          else { [Threading.Thread]::Sleep(100) }
        }
      }
      $record.afterClose += $snapshot
    }
    $record.status='captured'
  } catch {
    $record.status='failed'; $record.error=$_.Exception.Message
    try {
      $record.windows=@($bench.FailureWindows())
      if($bench.Window -ne [IntPtr]::Zero) {
        $frame=Get-Frame $bench
        try {$frame.Save((Join-Path $outputDir "frame-failed-$trial.png"),[Drawing.Imaging.ImageFormat]::Png)} finally {$frame.Dispose()}
      }
    } catch {$record.windowEvidenceError=$_.Exception.Message}
    try {
      $record.jobPids=@($bench.Pids())
      $record.jobImages=@($record.jobPids|ForEach-Object {Get-Process -Id $_ -ErrorAction SilentlyContinue} |ForEach-Object ProcessName)
      if($Product -eq 'monitor'){$record.webViewAttribution=@(Get-WebViewEvidence $bench $before $child.WEBVIEW2_USER_DATA_FOLDER)}
    } catch {$record.processEvidenceError=$_.Exception.Message}
    throw
  }
  finally {
    try {
      try {if($WebViewBreakawayControl -and $record.Contains('webViewAttribution')) {
        $seen=@{}
        foreach($w in @($record.webViewAttribution)+@(Get-WebViewEvidence $bench $before $child.WEBVIEW2_USER_DATA_FOLDER)) {
          $seen["$($w.pid)/$($w.creationUtc)"]=$w
        }
        $record.webViewAttribution=@($seen.Values)
      }} catch {$record.cleanupEvidenceError=$_.Exception.Message}
      finally {$bench.Dispose(); $bench.CheckFocus()}
      if($record.Contains('webViewAttribution')) {
        foreach($owned in @($record.webViewAttribution|Where-Object {!$_.inJob})) {
          $p=Get-CimInstance Win32_Process -Filter ("ProcessId="+$owned.pid)
          if($WebViewBreakawayControl -and $p -and $p.CreationDate.ToUniversalTime().ToString('o') -eq $owned.creationUtc -and
              $p.ExecutablePath -ieq (Join-Path $env:NAVAK_BENCH_WEBVIEW2_RUNTIME 'msedgewebview2.exe')) {
            $process=Get-Process -Id $owned.pid -ErrorAction SilentlyContinue
            if($process) {
              try {
                $null=$process.SafeHandle
                if([Math]::Abs(($process.StartTime.ToUniversalTime()-$p.CreationDate.ToUniversalTime()).Ticks) -lt 10) {
                  if(!$process.HasExited){$process.Kill();[void]$process.WaitForExit(5000)}
                }
              } finally {$process.Dispose()}
            }
            $p=Get-CimInstance Win32_Process -Filter ("ProcessId="+$owned.pid)
          }
          if($p -and $p.CreationDate.ToUniversalTime().ToString('o') -eq $owned.creationUtc) {throw 'An attributed WebView process is still outside the closed job; stop this VM block.'}
        }
      }
      if($WebViewBreakawayControl -and @(Get-OutsideCandidates|Where-Object {$_ -notin $before}).Count){throw 'A new relevant process survived the diagnostic control.'}
      if($record.Contains('cleanupEvidenceError')){throw 'Unable to confirm attribution before diagnostic cleanup.'}
      $record.treeClosed=$true
    }
    catch { $record.status='failed'; $record.error=$_.Exception.Message; throw }
    finally { $record | ConvertTo-Json -Depth 8 | Set-Content -Encoding utf8 (Join-Path $outputDir "trial-$trial.json") }
  }
}
