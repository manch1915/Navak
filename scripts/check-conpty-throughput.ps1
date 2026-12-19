# Measure both Windows terminal backends with the original end-marker and time limits.
[CmdletBinding()]
param([ValidateSet('debug', 'release')] [string]$Profile = 'release')
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location -LiteralPath $root
& (Join-Path $PSScriptRoot 'test-conpty-throughput-report.ps1')
$arguments = @('test', '--locked', '-p', 'navak-term', '--test', 'conpty', '--no-run', '--message-format=json-render-diagnostics')
if ($Profile -eq 'release') { $arguments += '--release' }
$artifacts = @(cargo @arguments | ForEach-Object {
    $message = $_ | ConvertFrom-Json
    if ($message.reason -eq 'compiler-artifact' -and $message.target.name -eq 'conpty' -and $message.profile.test -and $message.executable) {
        $message.executable
    }
})
if ($LASTEXITCODE -or $artifacts.Count -ne 1) { throw 'Expected the compiled ConPTY test executable.' }
$exe = Get-Item -LiteralPath $artifacts[0]
$writer = Join-Path $exe.DirectoryName 'navak-test-burst-writer.exe'
& rustc --edition=2024 -C opt-level=3 -o $writer (Join-Path $root 'crates/navak-term/tests/fixtures/burst_writer.rs')
if ($LASTEXITCODE) { throw 'The benchmark writer did not compile.' }
$env:NAVAK_TEST_BURST_WRITER = $writer
& (Join-Path $PSScriptRoot 'conpty.ps1') $exe.DirectoryName
$env:NAVAK_TEST_TERMINAL_NO_PROFILE = '1'
$env:NAVAK_TEST_OFFSCREEN = '1'
& $exe.FullName --test-threads=1
if ($LASTEXITCODE) { throw 'Functional checks of the terminal backends failed.' }
$output = @(& $exe.FullName a_50_mb_burst_should_pass_within_its_time_limit --exact --include-ignored --test-threads=1 --nocapture 2>&1)
$exitCode = $LASTEXITCODE
$output | Write-Output
$log = $output -join "`n"
$shell = & (Join-Path $PSScriptRoot 'check-conpty-throughput-report.ps1') -Report $log -Profile $Profile
if ($exitCode) { throw "Terminal throughput test returned $exitCode." }
if ($log -notmatch 'test result: ok\. 1 passed; 0 failed') { throw 'Expected one executed throughput test.' }
if ($Profile -eq 'release') {
    if ($null -eq $shell) { throw 'Missing system shell measurement.' }
    $verdict = if ($shell.met) { 'met' } else { 'missed' }
    $result = "System cmd type $($shell.elapsedMs) ms, Windows control $($shell.controlMs) ms, target $($shell.budgetMs) ms ($verdict)."
    if ($shell.met) { Write-Output $result } else { Write-Warning $result }
    if ($env:GITHUB_OUTPUT) {
        @(
            "cmd_ms=$($shell.elapsedMs)"
            "control_ms=$($shell.controlMs)"
            "cmd_verdict=$verdict"
        ) | Add-Content -LiteralPath $env:GITHUB_OUTPUT -Encoding utf8
    }
}
