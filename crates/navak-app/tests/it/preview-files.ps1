# Offline filesystem regressions. All paths below belong to a newly allocated test directory.
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '../../../../scripts/installed-preview-files.ps1')
function Check([bool]$Condition, [string]$Message) {
    if (-not $Condition) { throw $Message }
}
function MustFail([scriptblock]$Action) {
    try { & $Action } catch { return }
    throw 'Expected the fixture operation to fail'
}
$testParent = [IO.Path]::TrimEndingDirectorySeparator((Get-Item -LiteralPath ([IO.Path]::GetTempPath())).FullName)
$testName = 'navak-preview-files-' + [guid]::NewGuid().ToString('N')
$testRoot = (New-Item -ItemType Directory -Path (Join-Path $testParent $testName)).FullName
$id = [guid]::NewGuid().ToString('N')
$cases = (New-Item -ItemType Directory -Path (Join-Path $testRoot 'cases')).FullName
$profiles = (New-Item -ItemType Directory -Path (Join-Path $testRoot 'profiles')).FullName
$case = (New-Item -ItemType Directory -Path (Join-Path $cases $id)).FullName
$profile = (New-Item -ItemType Directory -Path (Join-Path $profiles "navak-preview-$id")).FullName
$package = (New-Item -ItemType Directory -Path (Join-Path $case 'package')).FullName
$receipt = Join-Path $case 'reviewed-fixture.json'
$names = 'navak-engine.exe', 'navak-app.exe', 'navak-browser.exe'
try {
    foreach ($name in $names) { [IO.File]::WriteAllText((Join-Path $package $name), 'fixture') }
    Publish-PreviewReceipt $cases $id 'one'
    MustFail { Publish-PreviewReceipt $cases $id 'two' }
    Check ([IO.File]::ReadAllText($receipt) -ceq 'one') 'An existing receipt was replaced'
    Check (-not (Get-ChildItem -LiteralPath $case -Filter '*.tmp' -Force)) 'Receipt staging file leaked'

    $busy = [IO.File]::Open((Join-Path $package $names[2]), 'Open', 'Read', 'None')
    try { MustFail { Remove-PreviewPackage $cases $id } } finally { $busy.Dispose() }
    foreach ($name in $names) { Check ([IO.File]::Exists((Join-Path $package $name))) 'Busy cleanup removed another executable' }
    Check ([IO.File]::Exists($receipt)) 'Busy cleanup lost the receipt'
    $foreign = Join-Path $package 'keep.txt'
    [IO.File]::WriteAllText($foreign, 'foreign')
    Remove-PreviewPackage $cases $id
    Check ([IO.File]::ReadAllText($foreign) -ceq 'foreign') 'Cleanup touched an unknown file'
    Check (@(Get-ChildItem -LiteralPath $package -Force).Count -eq 1) 'Owned executables were left in the package'
    [IO.File]::Delete($foreign)
    Remove-PreviewPackage $cases $id
    Check (-not [IO.Directory]::Exists($package)) 'Empty package survived cleanup'

    $outside = (New-Item -ItemType Directory -Path (Join-Path $testRoot 'outside')).FullName
    $data = (New-Item -ItemType Directory -Path (Join-Path $profile 'home')).FullName
    $target = Join-Path $outside 'keep.txt'
    [IO.File]::WriteAllText($target, 'outside')
    $link = Join-Path $data 'link'
    $null = New-Item -ItemType Junction -Path $link -Target $outside
    try { MustFail { Remove-PreviewData $profiles $id } } finally { [IO.Directory]::Delete($link) }
    Check ([IO.File]::ReadAllText($target) -ceq 'outside') 'Profile cleanup followed a junction'
    $unknown = Join-Path $profile 'keep.txt'
    [IO.File]::WriteAllText($unknown, 'unmanaged')
    Remove-PreviewData $profiles $id
    Check ([IO.File]::ReadAllText($unknown) -ceq 'unmanaged') 'Unknown profile-root file was removed'
    Check (-not [IO.Directory]::Exists($data)) 'Managed profile data survived cleanup'
    [IO.File]::Delete($unknown)
    Remove-PreviewData $profiles $id
    Check (-not [IO.Directory]::Exists($profile)) 'Empty run directory survived cleanup'

    [IO.File]::Delete($receipt)
    Remove-EmptyPreviewDirectory $cases $id
    Check (-not [IO.Directory]::Exists($case)) 'Empty case directory survived cleanup'

    # Exercise the actual wrapper with text-file stand-ins. No Cargo installation, window or engine is used.
    $scripts = [IO.Directory]::CreateDirectory((Join-Path $testRoot 'repo/scripts')).FullName
    foreach ($name in 'installed-preview-files.ps1', 'test-installed-preview.ps1') {
        Copy-Item -LiteralPath (Join-Path $PSScriptRoot "../../../../scripts/$name") -Destination $scripts
    }
    foreach ($relative in 'debug/navak-engine.exe','debug/navak-app.exe','preview-helper/release/navak-browser.exe') {
        $file = Join-Path $testRoot "target/$relative"
        $null = [IO.Directory]::CreateDirectory((Split-Path -Parent $file))
        [IO.File]::WriteAllText($file, 'stand-in')
    }
    $testClient = Join-Path $testRoot 'it.ps1'
    [IO.File]::WriteAllText($testClient, @'
foreach ($entry in @{
    USERPROFILE='user'; APPDATA='user/AppData/Roaming'; LOCALAPPDATA='user/AppData/Local';
    TEMP='user/AppData/Local/Temp'; TMP='user/AppData/Local/Temp'; NAVAK_HOME='home'
}.GetEnumerator()) {
    $expected = [IO.Path]::GetFullPath((Join-Path $env:NAVAK_PREVIEW_TEST_RUN $entry.Value))
    if ([Environment]::GetEnvironmentVariable($entry.Key) -ne $expected -or -not [IO.Directory]::Exists($expected)) {
        throw "Unexpected process profile for $($entry.Key)"
    }
}
if ($env:STUB_SCENE -ne 'resume' -and ((Test-Path -LiteralPath (Join-Path $env:NAVAK_PREVIEW_TEST_RUN 'tmp')) -or
    (Test-Path -LiteralPath (Join-Path $env:NAVAK_PREVIEW_TEST_RUN 'roaming')))) { throw 'New fixture created obsolete profile roots' }
if ($args[0] -like '*prepare_owner*') {
    if ($env:STUB_SCENE -eq 'decline') { 'owner declined'; exit 1 }
    foreach ($relative in 'home/config/config.toml', 'home/data/navak.db', 'home/session-id',
        'local/preview-project/.navak/launch.toml', 'local/preview-project/fake_dev_server.exe') {
        $file = Join-Path $env:NAVAK_PREVIEW_TEST_RUN $relative
        $null = [IO.Directory]::CreateDirectory((Split-Path -Parent $file))
        [IO.File]::WriteAllText($file, 'fixture')
    }
    if ($env:STUB_SCENE -eq 'collision') {
        $case = Split-Path -Parent (Split-Path -Parent $env:NAVAK_MEASURE_ENGINE)
        [IO.File]::WriteAllText((Join-Path $case 'reviewed-fixture.json'), 'foreign')
    }
}
if ($env:STUB_SCENE -eq 'busy' -and $args[0] -like '*debugging_marker*') {
    $global:busyPreview = [IO.File]::Open($env:NAVAK_MEASURE_ENGINE, 'Open', 'Read', 'None')
}
'test result: ok. 1 passed;'
exit 0
'@)
    $runner = Join-Path $testRoot 'run.ps1'
    [IO.File]::WriteAllText($runner, @'
param([string]$Scene, [string]$Id)
$ErrorActionPreference = 'Stop'
$env:STUB_SCENE = $Scene
$env:PATH = ''
$env:TEMP = [IO.Directory]::CreateDirectory((Join-Path $PSScriptRoot 'stub-temp')).FullName
$env:TMP = $env:TEMP
$env:CARGO_TARGET_DIR = Join-Path $PSScriptRoot 'target'
class NavakPreviewFront {
    static [int] GetForegroundWindow() { return 1 }
    static [string] DatabaseId([string]$name) { return 'stub-file-id' }
}
function Add-Type { }
function cargo {
    if ($args[0] -eq 'test') {
        @{reason='compiler-artifact';target=@{name='it'};executable=(Join-Path $PSScriptRoot 'it.ps1')} | ConvertTo-Json -Compress
    }
    $global:LASTEXITCODE = 0
}
$driver = Join-Path $PSScriptRoot 'repo/scripts/test-installed-preview.ps1'
try {
    if ($Scene -eq 'review') { & $driver -ReviewOnly }
    elseif ($Scene -eq 'resume') { & $driver -ResumeId $Id }
    else { & $driver -PrepareOwner }
    exit $LASTEXITCODE
} finally { if ($global:busyPreview) { $global:busyPreview.Dispose() } }
'@)
    $shell = (Get-Process -Id $PID).Path
    $report = & $shell -NoProfile -NonInteractive -File $runner -Scene review 2>&1
    Check ($LASTEXITCODE -eq 0) "Review-only fixture failed: $report"
    $dest = Join-Path $testRoot 'repo/.local/preview-test'
    $left = @(Get-ChildItem -LiteralPath $dest -Recurse -Force | ForEach-Object Name)
    Check ($left.Count -eq 0) "Review-only left fixture entries: $left ($report)"
    $report = & $shell -NoProfile -NonInteractive -File $runner -Scene decline 2>&1
    Check ($LASTEXITCODE -ne 0) 'Declined preparation was reported as completed'
    Check (-not (Get-ChildItem -LiteralPath $dest -Force)) 'Declined preparation left a package or lock'
    $report = & $shell -NoProfile -NonInteractive -File $runner -Scene collision 2>&1
    Check ($LASTEXITCODE -ne 0 -and -not ($report -match 'Approved fixture retained|Approved fixture ID')) "Failed publication was not reported correctly: $report"
    $foreignCase = @(Get-ChildItem -LiteralPath $dest -Directory)
    Check ($foreignCase.Count -eq 1) 'Expected the independent file to keep its parent'
    $foreignReceipt = Join-Path $foreignCase[0].FullName 'reviewed-fixture.json'
    Check ([IO.File]::ReadAllText($foreignReceipt) -ceq 'foreign') 'A failed publication removed an unrelated file'
    Check (@(Get-ChildItem -LiteralPath $foreignCase[0].FullName -Force).Count -eq 1) 'Failed publication kept managed output'

    $report = & $shell -NoProfile -NonInteractive -File $runner -Scene busy 2>&1
    Check ($LASTEXITCODE -ne 0 -and ($report -match 'busy or unwritable')) "Busy executable was not reported: $report"
    $activeCase = @(Get-ChildItem -LiteralPath $dest -Directory | Where-Object Name -ne $foreignCase[0].Name)
    Check ($activeCase.Count -eq 1) 'Expected exactly one approved stand'
    $activeId = $activeCase[0].Name
    Check ([IO.File]::Exists((Join-Path $activeCase[0].FullName 'reviewed-fixture.json'))) 'Busy cleanup destroyed approval'
    # A retained stand from the previous layout has the same receipt and project, but no nested AppData.
    $savedReceipt = [IO.File]::ReadAllText((Join-Path $activeCase[0].FullName 'reviewed-fixture.json'))
    $oldRun = Get-PreviewChild (Join-Path $testRoot 'stub-temp') "navak-preview-$activeId" $true
    $oldUser = Get-PreviewChild $oldRun.FullName 'user' $true
    $newData = Get-PreviewChild $oldUser.FullName 'AppData' $true
    Rename-Item -LiteralPath $newData.FullName -NewName 'previous-test-profile'
    foreach ($name in 'tmp', 'roaming') { $null = New-Item -ItemType Directory -Path (Join-Path $oldRun.FullName $name) }
    $profileLink = Join-Path $oldUser.FullName 'AppData'
    $null = New-Item -ItemType Junction -Path $profileLink -Target $outside
    try {
        $report = & $shell -NoProfile -NonInteractive -File $runner -Scene resume -Id $activeId 2>&1
        Check ($LASTEXITCODE -ne 0 -and ($report -match 'Unexpected preview fixture entry')) 'Retry accepted a redirected AppData'
        Check (-not [IO.Directory]::Exists((Join-Path $outside 'Local'))) 'Retry created directories through a junction'
    } finally { [IO.Directory]::Delete($profileLink) }
    Check ([IO.File]::ReadAllText((Join-Path $activeCase[0].FullName 'reviewed-fixture.json')) -ceq $savedReceipt) 'Retry changed the original receipt'
    $held = [Threading.Mutex]::new($true, "Local\NavakInstalledPreview-$activeId")
    try {
        $report = & $shell -NoProfile -NonInteractive -File $runner -Scene resume -Id $activeId 2>&1
        Check ($LASTEXITCODE -ne 0 -and ($report -match 'Another check is using')) 'A concurrent retry entered the stand'
    } finally { $held.ReleaseMutex(); $held.Dispose() }
    $report = & $shell -NoProfile -NonInteractive -File $runner -Scene resume -Id $activeId 2>&1
    Check ($LASTEXITCODE -eq 0) "The approved stand could not be retried: $report"
    Check (-not [IO.Directory]::Exists($activeCase[0].FullName)) 'Successful retry left its package or lock'
    Check ([IO.File]::ReadAllText($foreignReceipt) -ceq 'foreign') 'Another fixture was touched during retry'
} finally {
    $scratch = Get-PreviewChild $testParent $testName $true
    if ($scratch -and $scratch.FullName -eq $testRoot) { Remove-Item -LiteralPath $scratch.FullName -Recurse -Force }
}
