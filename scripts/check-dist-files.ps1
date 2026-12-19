# Verify the inventory emitted by dist.ps1. Installed layouts may also contain
# metadata added by Velopack. Never interpret a path from the inventory as an
# input file: compare it with entries enumerated under the supplied directory.
[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string]$Directory,
    [switch]$Installed
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$layout = Get-Item -LiteralPath $Directory -Force
$reparse = [IO.FileAttributes]::ReparsePoint
if (!$layout.PSIsContainer -or ($layout.Attributes -band $reparse)) {
    throw 'Expected a distribution directory.'
}
$manifest = Get-Item -LiteralPath (Join-Path $layout.FullName 'SHA256SUMS') -Force
if ($manifest.PSIsContainer -or ($manifest.Attributes -band $reparse)) {
    throw 'Expected SHA256SUMS to be a regular file.'
}

$pending = [Collections.Generic.Dictionary[string,string]]::new([StringComparer]::OrdinalIgnoreCase)
$folders = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
foreach ($line in [IO.File]::ReadLines($manifest.FullName, [Text.Encoding]::UTF8)) {
    if ($line -cnotmatch '^([0-9a-fA-F]{64})  (.+)$') { throw 'Invalid SHA256SUMS row.' }
    $hash = $Matches[1]
    $name = $Matches[2]
    if ($name -match '[:\\]|^/|/$|//|(?:^|/)\.{1,2}(?:/|$)' -or $name -ieq 'SHA256SUMS' -or $pending.ContainsKey($name)) {
        throw "Invalid or duplicate path in SHA256SUMS: $name"
    }
    $pending.Add($name, $hash)
    $parent = $name.LastIndexOf('/')
    while ($parent -ge 0) {
        [void]$folders.Add($name.Substring(0, $parent))
        $parent = $name.LastIndexOf('/', $parent - 1)
    }
}
# Older releases can have fewer helpers. On installation check the inventory
# shipped with that release. New packages must include the current runtime.
$required = @('navak.exe', 'navak-engine.exe', 'navak-app.exe')
if (!$Installed) {
    $required += @('OpenConsole.exe', 'conpty.dll', 'LICENSE', 'THIRD-PARTY-LICENSES.txt',
        'THIRD-PARTY-LICENSES.html', 'navak-plugin-host.exe', 'navak-browser-host.exe', 'navak-browser.exe', 'navak-artifact-render.exe',
        'artifact-lib/markdown.css', 'artifact-lib/mermaid.css', 'artifact-lib/mermaid-init.mjs',
        'artifact-lib/mermaid.min.js', 'Mermaid-LICENSES.txt', 'Artifact-renderer-LICENSES.html')
}
foreach ($name in $required) {
    if (!$pending.ContainsKey($name)) { throw "File missing from SHA256SUMS: $name" }
}

$count = $pending.Count
$stack = [Collections.Generic.Stack[IO.DirectoryInfo]]::new()
$stack.Push($layout)
while ($stack.Count) {
    foreach ($entry in $stack.Pop().EnumerateFileSystemInfos()) {
        $relative = $entry.FullName.Substring($layout.FullName.Length).TrimStart('\').Replace('\', '/')
        if ($entry.Attributes -band $reparse) {
            if (!$Installed -or $folders.Contains($relative) -or $pending.ContainsKey($relative)) {
                throw "Expected a regular payload entry: $relative"
            }
        } elseif ($entry -is [IO.DirectoryInfo]) {
            if (!$Installed -or $folders.Contains($relative)) { $stack.Push($entry) }
        } elseif ($pending.ContainsKey($relative)) {
            $actual = (Get-FileHash -LiteralPath $entry.FullName -Algorithm SHA256).Hash
            if ($actual -ine $pending[$relative]) { throw "SHA-256 mismatch: $relative" }
            [void]$pending.Remove($relative)
        } elseif (!$Installed -and $relative -ine 'SHA256SUMS') {
            throw "File missing from SHA256SUMS: $relative"
        }
    }
}
if ($pending.Count) {
    throw ('Missing distribution file(s): ' + (($pending.Keys | Sort-Object) -join ', '))
}
$count
