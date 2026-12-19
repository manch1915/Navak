# Private filesystem operations for test-installed-preview.ps1.
function Get-PreviewChild([string]$Parent, [string]$Name, [bool]$Directory) {
    if (-not [IO.Path]::IsPathFullyQualified($Parent) -or $Name -in '.', '..' -or
        [IO.Path]::GetFileName($Name) -cne $Name) { throw 'Invalid preview fixture path' }
    $parentItem = Get-Item -LiteralPath $Parent -Force
    if (-not $parentItem.PSIsContainer -or ($parentItem.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'Unexpected preview parent directory'
    }
    $path = [IO.Path]::GetFullPath((Join-Path $parentItem.FullName $Name))
    if (-not (Test-Path -LiteralPath $path)) { return }
    $item = Get-Item -LiteralPath $path -Force
    if ($item.FullName -ne $path -or $item.Name -cne $Name -or $item.PSIsContainer -ne $Directory -or
        ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw "Unexpected preview fixture entry: $Name" }
    $item
}

function Remove-EmptyPreviewDirectory([string]$Parent, [string]$Name) {
    $item = Get-PreviewChild $Parent $Name $true
    if ($item -and -not (Get-ChildItem -LiteralPath $item.FullName -Force | Select-Object -First 1)) {
        [IO.Directory]::Delete($item.FullName, $false)
    }
}

function Publish-PreviewReceipt([string]$CaseParent, [string]$Id, [string]$Json) {
    $case = Get-PreviewChild $CaseParent $Id $true
    if (-not $case -or $Id -cnotmatch '\A[0-9a-f]{32}\z') { throw 'Missing preview fixture directory' }
    $temporary = Join-Path $case.FullName ("receipt-{0}.tmp" -f [guid]::NewGuid().ToString('N'))
    $receipt = Join-Path $case.FullName 'reviewed-fixture.json'
    $file = [IO.File]::Open($temporary, 'CreateNew', 'Write', 'None')
    $published = $false
    try {
        try {
            $bytes = [Text.Encoding]::UTF8.GetBytes($Json)
            $file.Write($bytes, 0, $bytes.Length)
            $file.Flush($true)
        } finally { $file.Dispose() }
        [IO.File]::Move($temporary, $receipt)
        $published = $true
    } finally {
        if (-not $published) { [IO.File]::Delete($temporary) }
    }
}

function Get-IdlePreviewBinaries([string]$CaseParent, [string]$Id) {
    if ($Id -cnotmatch '\A[0-9a-f]{32}\z') { throw 'Invalid preview fixture ID' }
    $case = Get-PreviewChild $CaseParent $Id $true
    if (-not $case) { throw 'Missing preview fixture directory' }
    $package = Get-PreviewChild $case.FullName 'package' $true
    if (-not $package) { return }
    foreach ($name in 'navak-engine.exe', 'navak-app.exe', 'navak-browser.exe') {
        $exe = Get-PreviewChild $package.FullName $name $false
        if ($exe) {
            try { [IO.File]::Open($exe.FullName, 'Open', 'ReadWrite', 'None').Dispose() }
            catch { throw "Preview package file $name is busy or unwritable. If an earlier fixture process is running, wait for it to exit." }
            $exe
        }
    }
}

function Remove-PreviewPackage([string]$CaseParent, [string]$Id) {
    # Do not remove part of the package before discovering a live process in it.
    $binaries = @(Get-IdlePreviewBinaries $CaseParent $Id)
    foreach ($binary in $binaries) { Remove-Item -LiteralPath $binary.FullName -Force }
    Remove-EmptyPreviewDirectory (Join-Path $CaseParent $Id) 'package'
}

function Remove-PreviewData([string]$RunParent, [string]$Id) {
    if ($Id -cnotmatch '\A[0-9a-f]{32}\z') { throw 'Invalid preview fixture ID' }
    $run = Get-PreviewChild $RunParent "navak-preview-$Id" $true
    if (-not $run) { return }
    # These profile roots are allocated by the script for this installation. Leave unrecognized siblings in place.
    $roots = foreach ($name in 'home', 'tmp', 'local', 'roaming', 'user', 'fixture-cli', 'fixture-codex') {
        Get-PreviewChild $run.FullName $name $true
    }
    foreach ($root in $roots) {
        $pending = [Collections.Generic.Stack[string]]::new()
        $pending.Push($root.FullName)
        while ($pending.Count) {
            foreach ($child in Get-ChildItem -LiteralPath $pending.Pop() -Force) {
                if ($child.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Redirected entry in disposable preview data' }
                if ($child.PSIsContainer) { $pending.Push($child.FullName) }
            }
        }
    }
    foreach ($root in $roots) { Remove-Item -LiteralPath $root.FullName -Recurse -Force }
    Remove-EmptyPreviewDirectory $RunParent $run.Name
}
