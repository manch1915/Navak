# Offline checks for the Sandbox kit. Only synthetic files are created.
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Assert-Check([bool]$Condition, [string]$Message) {
    if (!$Condition) { throw $Message }
}

$prepare = Join-Path $PSScriptRoot 'installer-sandbox.ps1'
$compare = Join-Path $PSScriptRoot 'install-diff.ps1'
$temp = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\')
$leaf = 'navak-installer-test-' + [guid]::NewGuid().ToString('N')
$work = [IO.Directory]::CreateDirectory((Join-Path $temp $leaf)).FullName
try {
    $package = [IO.Directory]::CreateDirectory((Join-Path $work 'package [test] & space')).FullName
    $output = Join-Path $work 'prepared [test] & space'
    $setup = Join-Path $package 'Fixture Setup.exe'
    [IO.File]::WriteAllText($setup, 'synthetic, not executable')
    [IO.File]::WriteAllText((Join-Path $package 'unrelated.txt'), 'leave in original folder')
    $wsb = & $prepare -Setup $setup -Version '0.1.2-test.1' -OutputDirectory $output
    [xml]$xml = [IO.File]::ReadAllText($wsb)
    $config = $xml.Configuration
    $mapped = @($config.MappedFolders.MappedFolder)
    Assert-Check ($mapped.Count -eq 2) 'Expected exactly two mappings'
    $inputDir = $mapped[0].HostFolder
    $resultDir = $mapped[1].HostFolder
    $run = Split-Path $wsb
    Assert-Check ($inputDir -eq (Join-Path $run 'input') -and $mapped[0].ReadOnly -eq 'true') 'Unexpected input mapping'
    Assert-Check ($resultDir -eq (Join-Path $run 'results') -and $mapped[1].ReadOnly -eq 'false') 'Unexpected result mapping'
    Assert-Check ($mapped[0].SandboxFolder -eq 'C:\NavakCheck\Input' -and $mapped[1].SandboxFolder -eq 'C:\NavakCheck\Results') 'Unexpected guest mappings'
    Assert-Check ($config.Networking -eq 'Disable' -and $config.ClipboardRedirection -eq 'Disable') 'Expected an isolated Sandbox'
    Assert-Check ($config.LogonCommand.Command -match 'powershell\.exe\b.*-NoProfile\b.*-File C:\\NavakCheck\\Input\\installer-sandbox\.ps1 -Guest$') 'Unexpected logon command'
    Assert-Check (@(Get-ChildItem -LiteralPath $resultDir -Force).Count -eq 0) 'Preparation must not produce a guest receipt'
    $expected = @('check-dist-files.ps1', 'fixture.json', 'install-diff.ps1', 'installer-sandbox.ps1', 'installer-smoke.ps1', 'install-only-checks.txt', 'install-report.ps1', 'Setup.exe')
    $actual = @(Get-ChildItem -LiteralPath $inputDir -File | ForEach-Object Name)
    Assert-Check (@(Compare-Object $expected $actual).Count -eq 0) 'Unexpected input file'
    $metadata = Get-Content -LiteralPath (Join-Path $inputDir 'fixture.json') -Raw | ConvertFrom-Json
    Assert-Check ($metadata.version -eq '0.1.2-test.1' -and $metadata.sha256 -eq (Get-FileHash -LiteralPath $setup).Hash) 'Wrong package metadata'
    foreach ($name in 'installer-smoke.ps1', 'check-dist-files.ps1', 'install-diff.ps1', 'installer-sandbox.ps1', 'install-report.ps1') {
        $copy = Join-Path $inputDir $name
        Assert-Check ((Get-FileHash -LiteralPath $copy).Hash -eq (Get-FileHash -LiteralPath (Join-Path $PSScriptRoot $name)).Hash) "Wrong staged $name"
        $tokens = $null
        $errors = $null
        [void][Management.Automation.Language.Parser]::ParseFile($copy, [ref]$tokens, [ref]$errors)
        Assert-Check ($errors.Count -eq 0) "The current PowerShell cannot parse $name"
    }

    $contract = Join-Path $inputDir 'install-only-checks.txt'
    Assert-Check ((Get-FileHash -LiteralPath $contract).Hash -eq (Get-FileHash -LiteralPath (Join-Path $PSScriptRoot 'install-only-checks.txt')).Hash) 'Wrong check list'
    $validate = Join-Path $inputDir 'install-report.ps1'
    $rows = @(foreach ($line in Get-Content -LiteralPath $contract) {
        $stage, $result, $name, $marker = $line.Split('|')
        [pscustomobject]@{ Stage=$stage; Result=$result; Check=$name; Fact="fixture\$marker" }
    })
    Assert-Check (& $validate -Rows $rows) 'Complete install-only fixture should pass'
    $manifest = $rows | Where-Object Check -eq 'Setup.exe manifest'
    $manifest.Check = 'Setup.exe requests no elevation'
    $manifest.Result = 'PASS'
    Assert-Check (& $validate -Rows $rows) 'Complete SDK fixture should pass'
    Assert-Check (!(& $validate -Rows @($rows[2]))) 'A single PASS should fail'
    Assert-Check (!(& $validate -Rows $rows[0..($rows.Count - 2)])) 'Missing final check should fail'
    $rows[-1] = $rows[-2]
    Assert-Check (!(& $validate -Rows $rows)) 'Duplicated marker should fail'

    [IO.File]::AppendAllText($setup, ' second fixture')
    $second = & $prepare -Setup $setup -Version '0.1.3' -OutputDirectory $output
    Assert-Check ($second -ne $wsb -and $metadata.sha256 -eq (Get-FileHash -LiteralPath (Join-Path $inputDir 'Setup.exe')).Hash) 'Second preparation altered the first kit'
    $refused = $false
    try { & (Join-Path $inputDir 'installer-sandbox.ps1') -Guest }
    catch { if ($_.Exception.Message -notlike '*generated .wsb*') { throw }; $refused = $true }
    Assert-Check $refused 'The guest entry must refuse a direct host invocation'


    # The installed directory can also contain Velopack metadata. A file named
    # by dist's inventory must still exist and contain the recorded bytes.
    $installed = [IO.Directory]::CreateDirectory((Join-Path $work 'installed [fixture]')).FullName
    $nested = [IO.Directory]::CreateDirectory((Join-Path $installed 'artifact-lib')).FullName
    $names = @('navak.exe','navak-engine.exe','navak-app.exe','navak-plugin-host.exe','navak-browser-host.exe','navak-browser.exe',
        'navak-artifact-render.exe','conpty.dll','OpenConsole.exe','LICENSE','THIRD-PARTY-LICENSES.txt',
        'THIRD-PARTY-LICENSES.html','Artifact-renderer-LICENSES.html','Mermaid-LICENSES.txt',
        'artifact-lib/markdown.css','artifact-lib/mermaid.css','artifact-lib/mermaid-init.mjs','artifact-lib/mermaid.min.js')
    $hashes = foreach ($relative in $names) {
        $file = Join-Path $installed $relative
        [IO.File]::WriteAllText($file, "fixture $relative")
        '{0}  {1}' -f (Get-FileHash -Algorithm SHA256 -LiteralPath $file).Hash, $relative
    }
    [IO.File]::WriteAllLines((Join-Path $installed 'SHA256SUMS'), [string[]]$hashes)
    $verifyFiles = Join-Path $inputDir 'check-dist-files.ps1'
    Assert-Check ((& $verifyFiles -Directory $installed) -eq $names.Count) 'Complete package should be accepted'
    function vpk { throw 'The invalid payload reached the packager' }
    $hostFile = Join-Path $installed 'navak-plugin-host.exe'
    $heldFile = Join-Path $work 'held-host.exe'
    [IO.File]::Move($hostFile, $heldFile)
    $problem = ''
    try {
        & (Join-Path $PSScriptRoot 'pack.ps1') -DistDir $installed -Version '0.1.1' -OutputDir (Join-Path $work 'packages') | Out-Null
    } catch { $problem = $_.Exception.Message }
    Assert-Check ($problem -like 'Missing distribution file*navak-plugin-host.exe') 'Packaging accepted a missing plugin host'
    [IO.File]::Move($heldFile, $hostFile)
    # Older installed inventories are valid, but a new package must list the native host.
    $browserHost = Join-Path $installed 'navak-browser-host.exe'
    $inventory = Join-Path $installed 'SHA256SUMS'
    [IO.File]::Move($browserHost, $heldFile)
    $previousHashes = @($hashes | Where-Object { $_ -notmatch '  navak-browser-host\.exe$' })
    [IO.File]::WriteAllLines($inventory, [string[]]$previousHashes)
    Assert-Check ((& $verifyFiles -Directory $installed -Installed) -eq $previousHashes.Count) 'Older installed inventory was rejected'
    $problem = ''
    try {
        & (Join-Path $PSScriptRoot 'pack.ps1') -DistDir $installed -Version '0.1.1' -OutputDir (Join-Path $work 'packages') | Out-Null
    } catch { $problem = $_.Exception.Message }
    Assert-Check ($problem -like 'File missing from SHA256SUMS*navak-browser-host.exe') 'Packaging accepted an inventory without the browser extension host'
    [IO.File]::Move($heldFile, $browserHost)
    [IO.File]::WriteAllLines($inventory, [string[]]$hashes)
    [IO.File]::WriteAllText((Join-Path $installed 'sq.version'), 'package metadata')
    Assert-Check ((& $verifyFiles -Directory $installed -Installed) -eq $names.Count) 'Installed payload was not verified'
    $asset = Join-Path $nested 'markdown.css'
    [IO.File]::AppendAllText($asset, 'changed')
    $problem = ''
    try { & $verifyFiles -Directory $installed -Installed | Out-Null } catch { $problem = $_.Exception.Message }
    Assert-Check ($problem -like 'SHA-256 mismatch*markdown.css') 'Changed installed asset was accepted'
    [IO.File]::Delete($asset)
    $problem = ''
    try { & $verifyFiles -Directory $installed -Installed | Out-Null } catch { $problem = $_.Exception.Message }
    Assert-Check ($problem -like 'Missing distribution file*markdown.css') 'Missing installed asset was accepted'

    $before = Join-Path $work 'before.json'
    $after = Join-Path $work 'after.json'
    [IO.File]::WriteAllText($before, '["existing/Navak","other"]')
    foreach ($case in @(
        @{ entries='["existing/Navak","other","noise"]'; code=0 }
        @{ entries='["existing/Navak","other","AppData/Local/velopack"]'; code=0 }
        @{ entries='["existing/Navak","other","bad/AppDataXLocalYvelopack"]'; code=1 }
        @{ entries='["existing/Navak","other","unwanted/Navak"]'; code=1 }
    )) {
        [IO.File]::WriteAllText($after, $case.entries)
        & $compare -Before $before -After $after -Known '^AppData/Local/velopack\z' *> (Join-Path $work 'compare.log')
        Assert-Check ($LASTEXITCODE -eq $case.code) 'Wrong result for mixed snapshot entries'
    }
    [IO.File]::WriteAllText($after, '[]')
    [IO.File]::WriteAllText($before, '"existing/Navak"')
    & $compare -Before $before -After $after *> (Join-Path $work 'compare.log')
    Assert-Check ($LASTEXITCODE -eq 1) 'Missing a removed legacy single entry'
    [IO.File]::WriteAllText($before, '[]')
    & $compare -Before $before -After $after *> (Join-Path $work 'compare.log')
    Assert-Check ($LASTEXITCODE -eq 0) 'Empty snapshots should match'
    foreach ($bad in '[null]', '[["existing/Navak"]]', '{}') {
        [IO.File]::WriteAllText($after, $bad)
        $rejected = $false
        try { & $compare -Before $before -After $after }
        catch { $rejected = $true }
        Assert-Check $rejected "Invalid snapshot accepted: $bad"
    }
    Write-Output "PASS installer sandbox preparation and snapshot comparison (PowerShell $($PSVersionTable.PSVersion))"
} finally {
    $resolved = (Resolve-Path -LiteralPath $work).ProviderPath
    if ([IO.Path]::GetDirectoryName($resolved) -ne $temp -or [IO.Path]::GetFileName($resolved) -ne $leaf) {
        throw 'Unexpected test directory'
    }
    Remove-Item -LiteralPath $resolved -Recurse -Force
}
