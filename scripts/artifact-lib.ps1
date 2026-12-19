# Assemble offline assets next to the executables, outside artifact storage.
[CmdletBinding()]
param([Parameter(Mandatory)] [string]$Destination)

$ErrorActionPreference = 'Stop'
$source = Join-Path (Split-Path -Parent $PSScriptRoot) 'assets/artifact-lib'
$library = (New-Item -ItemType Directory -Force -Path (Join-Path $Destination 'artifact-lib')).FullName
foreach ($asset in 'markdown.css', 'mermaid.css', 'mermaid-init.mjs') {
    Copy-Item -LiteralPath (Join-Path $source $asset) -Destination $library
}
Copy-Item -LiteralPath (Join-Path $source 'vendor/Mermaid-LICENSES.txt') -Destination $Destination

$archive = [IO.File]::OpenRead((Join-Path $source 'vendor/mermaid-12.3.0.js.gz'))
$decoder = [IO.Compression.GZipStream]::new($archive, [IO.Compression.CompressionMode]::Decompress)
$temporary = Join-Path $library ([IO.Path]::GetRandomFileName())
try {
    $bundle = Join-Path $library 'mermaid.min.js'
    $output = [IO.File]::Open($temporary, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write)
    try { $decoder.CopyTo($output) } finally { $output.Dispose() }
    if ((Get-FileHash -LiteralPath $temporary -Algorithm SHA256).Hash -ne
        '336df803d87a38b70a01e736e666c8f7601d2ce42f5e47c8fafe5d721074b9a3') {
        throw 'artifact-lib: SHA-256 mismatch for the Mermaid 12.3.0 browser bundle'
    }
    Move-Item -Force -LiteralPath $temporary -Destination $bundle
} finally {
    $decoder.Dispose()
    $archive.Dispose()
    if ($temporary -and [IO.File]::Exists($temporary)) { [IO.File]::Delete($temporary) }
}
