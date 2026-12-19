# Run inside the guest after installer-smoke -InstallOnly. The ordered contract includes
# the two distinct marker files which the smoke checks on uninstall and reinstall.
param([object[]]$Rows)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$expected = @(Get-Content -LiteralPath (Join-Path $PSScriptRoot 'install-only-checks.txt') -Encoding UTF8)
if (!$Rows -or $Rows.Count -ne $expected.Count) { return $false }
for ($i = 0; $i -lt $Rows.Count; $i++) {
    $row = $Rows[$i]
    foreach ($field in 'Stage', 'Result', 'Check', 'Fact') {
        if ($null -eq $row -or $row.PSObject.Properties[$field] -eq $null -or $row.$field -isnot [string]) {
            return $false
        }
    }
    $parts = $expected[$i].Split('|')
    # The SDK is optional. If mt.exe found a manifest level, smoke checks it.
    if ($parts[2] -eq 'Setup.exe manifest' -and $row.Check -ceq 'Setup.exe requests no elevation') {
        $parts[1] = 'PASS'
        $parts[2] = $row.Check
    }
    if ($row.Stage -cne $parts[0] -or $row.Result -cne $parts[1] -or $row.Check -cne $parts[2]) { return $false }
    if ($parts.Length -eq 4 -and [IO.Path]::GetFileName($row.Fact) -cne $parts[3]) { return $false }
}
return $true
