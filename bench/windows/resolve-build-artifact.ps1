param([Parameter(Mandatory)][string]$Repository,[Parameter(Mandatory)][string]$RunId,
  [Parameter(Mandatory)][string]$Commit,[string]$Destination)
$ErrorActionPreference='Stop'
if($Repository -cne $env:GITHUB_REPOSITORY -or $Repository -notmatch '^[\w.-]+/[\w.-]+$' -or $RunId -notmatch '^[1-9]\d*$' -or $Commit -cnotmatch '^[a-f0-9]{40}$') {
  throw 'Expected this repository, a numeric release workflow run ID, and its full lowercase commit SHA.'
}
function Get-Api($endpoint) {
  $text=gh api "repos/$Repository/$endpoint"
  if($LASTEXITCODE){throw 'GitHub metadata lookup failed.'}
  $text|ConvertFrom-Json
}
$run=Get-Api "actions/runs/$RunId"
if($run.id -ne $RunId -or $run.repository.full_name -cne $Repository -or $run.head_repository.full_name -cne $Repository -or $run.path -cne '.github/workflows/release.yml' -or $run.head_sha -cne $Commit -or $run.status -ne 'completed') {throw 'Release provenance differs.'}
$jobs=Get-Api "actions/runs/$RunId/jobs?per_page=100&filter=latest"
$build=@($jobs.jobs|Where-Object {$_.name -ceq 'build, pack, smoke test' -and $_.status -ceq 'completed' -and $_.conclusion -ceq 'success' -and $_.run_id -eq $RunId -and $_.head_sha -ceq $Commit})
if($build.Count -ne 1){throw 'Expected one successful Windows build job at the specified SHA.'}
$listing=Get-Api "actions/runs/$RunId/artifacts?per_page=100"
$assets=@($listing.artifacts|Where-Object {$_.name -cmatch '^release-[0-9]+\.[0-9]+\.[0-9]+$' -and !$_.expired})
if($assets.Count -ne 1){throw 'Expected one unexpired release package.'}
$a=$assets[0]
if($a.workflow_run.id -ne $RunId -or $a.workflow_run.head_sha -cne $Commit -or $a.workflow_run.repository_id -ne $run.repository.id -or $a.workflow_run.head_repository_id -ne $run.repository.id -or $a.digest -cnotmatch '^sha256:[a-f0-9]{64}$'){throw 'Release artifact provenance differs.'}
$record=[ordered]@{repository=$Repository;runId=$RunId;commit=$Commit;buildJob=$build[0].html_url;artifactId=$a.id;archiveDigest=$a.digest;version=$a.name.Substring(8)}
if($Destination) {
  if($env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:RUNNER_OS -ne 'Windows' -or $env:GITHUB_ACTIONS -ne 'true'){throw 'Extraction requires a disposable hosted runner.'}
  if(Test-Path $Destination){throw 'Extract the verified artifact into a fresh directory.'}
  $zip=Join-Path $env:RUNNER_TEMP 'source-release-archive.zip'
  Invoke-WebRequest -Uri "https://api.github.com/repos/$Repository/actions/artifacts/$($a.id)/zip" -Headers @{Authorization="Bearer $env:GH_TOKEN"} -OutFile $zip
  if(('sha256:'+(Get-FileHash -LiteralPath $zip).Hash.ToLowerInvariant()) -cne $a.digest){throw 'Release archive SHA-256 differs from GitHub metadata.'}
  Expand-Archive -LiteralPath $zip -DestinationPath $Destination
}
[pscustomobject]$record
