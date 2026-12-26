[CmdletBinding()]
param([Parameter(Mandatory)][string]$Program,[Parameter(Mandatory)][string]$OutputDirectory)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
. (Join-Path $repo 'scripts/daily_task_common.ps1')
$tool = Join-Path $repo 'scripts/kernel_task_rollback.ps1'
$root = [IO.Path]::GetFullPath($OutputDirectory)
if (Test-Path -LiteralPath $root) { throw 'Use a fresh isolated output directory' }
$oldRoot = Join-Path $root 'previous'
$newRoot = Join-Path $root 'candidate'
$config = Join-Path $root 'config'
$backup = Join-Path $root 'rollback'
foreach ($directory in @($oldRoot,$newRoot,$config,(Join-Path $root 'work'))) {
    [IO.Directory]::CreateDirectory($directory) | Out-Null
}
foreach ($directory in @($oldRoot,$newRoot)) {
    $exe = Join-Path $directory 'ai-daily-report.exe'
    Copy-Item -LiteralPath $Program -Destination $exe
    $entry = @{path='ai-daily-report.exe';size=(Get-Item -LiteralPath $exe).Length;sha256=(Get-FileHash -LiteralPath $exe).Hash.ToLowerInvariant()}
    [IO.File]::WriteAllText((Join-Path $directory 'manifest.json'),(@{files=@($entry)} | ConvertTo-Json),[Text.UTF8Encoding]::new($false))
}
$settings = @{paths=@{
    work_dir=(Join-Path $root 'work'); data_dir=(Join-Path $root 'data'); db_dir=(Join-Path $root 'db')
    reports_dir=(Join-Path $root 'reports'); log_dir=(Join-Path $root 'logs')
}}
[IO.File]::WriteAllText((Join-Path $config 'settings.yaml'),($settings | ConvertTo-Json),[Text.UTF8Encoding]::new($false))

# These doubles shadow all Task Scheduler operations used by the rollback tool.
$global:kernelV2RollbackTestDefinitions = @{}
$global:kernelV2RollbackTestStates = @{}
$global:kernelV2RollbackTestFailOn = ''
$global:kernelV2RollbackTestEdits = 0
$global:kernelV2RollbackTestStage = 'preflight'
$global:kernelV2RollbackTestFaults = @{}
function New-Object([string]$ComObject) {
    if ($ComObject -cne 'Schedule.Service') { throw 'Unexpected COM object' }
    $service = [pscustomobject]@{}
    $service | Add-Member ScriptMethod Connect {}
    $service | Add-Member ScriptMethod GetFolder { param($path) return $this }
    $service | Add-Member ScriptMethod GetTask { param($name) return $this }
    $service | Add-Member ScriptMethod GetSecurityDescriptor {
        param($scope)
        if ($global:kernelV2RollbackTestFaults[$global:kernelV2RollbackTestStage] -eq 'security') { return 'changed-descriptor' }
        return 'synthetic-descriptor'
    }
    return $service
}
function Get-ScheduledTask([string]$TaskPath) {
    foreach ($name in $global:kernelV2RollbackTestStates.Keys) { [pscustomobject]@{TaskName=$name;State=$global:kernelV2RollbackTestStates[$name]} }
}
function Export-ScheduledTask([string]$TaskPath,[string]$TaskName) {
    $xml = $global:kernelV2RollbackTestDefinitions[$TaskName]
    switch ($global:kernelV2RollbackTestFaults[$global:kernelV2RollbackTestStage]) {
        'settings' { return $xml.Replace('IgnoreNew','Parallel') }
        'action' { return $xml.Replace('<Arguments>','<Arguments>changed ') }
    }
    return $xml
}
function Register-ScheduledTask {
    param($TaskPath,$TaskName,$Xml,[switch]$Force)
    $global:kernelV2RollbackTestDefinitions[$TaskName]=$Xml
}
function Disable-ScheduledTask([string]$TaskPath,[string]$TaskName) { $global:kernelV2RollbackTestStates[$TaskName]='Disabled' }
function Enable-ScheduledTask([string]$TaskPath,[string]$TaskName) {
    $global:kernelV2RollbackTestStates[$TaskName]='Ready'
    $global:kernelV2RollbackTestStage = 'enabled'
}
function New-ScheduledTaskAction([string]$Execute,[string]$Argument,[string]$WorkingDirectory) {
    return [pscustomobject]@{Execute=$Execute;Argument=$Argument;WorkingDirectory=$WorkingDirectory}
}
function Set-ScheduledTask([string]$TaskPath,[string]$TaskName,$Action) {
    if ($global:kernelV2RollbackTestFailOn -ceq $TaskName) { throw 'Injected action replacement failure' }
    $doc = [xml]$global:kernelV2RollbackTestDefinitions[$TaskName]
    $node = $doc.Task.Actions.Exec
    $node.Command=$Action.Execute
    $node.Arguments=$Action.Argument
    $node.WorkingDirectory=$Action.WorkingDirectory
    $global:kernelV2RollbackTestDefinitions[$TaskName]=$doc.OuterXml
    $global:kernelV2RollbackTestEdits++
    $global:kernelV2RollbackTestStage = 'replaced'
}
# Initialize a real, isolated report database for the cross-version rollback lock.
& (Join-Path $newRoot 'ai-daily-report.exe') --config-dir $config list | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'Could not initialize isolated report database' }
$previousPlans = @()
$candidatePlans = @()
foreach ($kind in @('daily','health')) {
    $plan = Get-ReportTaskPlan $oldRoot $config $kind
    $previousPlans += $plan
    $candidatePlans += Get-ReportTaskPlan $newRoot $config $kind
    # Use distinct historical dates and the default Enabled value omitted by Windows.
    $installed = $plan.xml -replace '<StartBoundary>\d{4}-\d\d-\d\dT','<StartBoundary>2001-01-01T'
    $installed = $installed.Replace('2001-01-01T23:', '2001-01-02T23:')
    $global:kernelV2RollbackTestDefinitions[$plan.task_name]=$installed.Replace('</StartBoundary><Enabled>true</Enabled>','</StartBoundary>')
    $global:kernelV2RollbackTestStates[$plan.task_name]='Ready'
}
& $tool -BackupDirectory $backup -PreviousRoot $oldRoot -CandidateRoot $newRoot -ConfigDirectory $config | Out-Null
$checks=0
$before = & $tool -Restore -BackupDirectory $backup | Out-String
foreach ($plan in $candidatePlans) {
    $plan.credential_present=$true
    $plan.capabilities_configured=$true
    $plan.model_check_verified=$true
    $generated = $plan.xml
    $preview = Install-ReportDailyTask -Plan $plan
    $result = Install-ReportDailyTask -Plan $plan -Apply
    $registered = $global:kernelV2RollbackTestDefinitions[$plan.task_name]
    if (-not $result.Applied -or @(Get-ReportTaskDifferences $plan $registered -RequireOwned).Count) {
        throw 'Expected the installer to switch to the candidate package'
    }
    if ($preview.Plan.xml -cne $registered -or $plan.xml -cne $generated) { throw 'Preview did not match the installed definition or mutated the input' }
    if ((Install-ReportDailyTask -Plan $plan -Apply).Applied) { throw 'Second install changed the same task' }
    $checks+=3
}
$after = & $tool -Restore -BackupDirectory $backup | Out-String
if ($after -cne $before) { throw 'Reinstalling on a later day changed the rollback preview' }
$checks++
foreach ($version in @(1,2)) {
    $legacy = Join-Path $root "receipt-v$version"
    [IO.Directory]::CreateDirectory($legacy) | Out-Null
    foreach ($kind in @('daily','health')) { Copy-Item -LiteralPath (Join-Path $backup "$kind.xml") -Destination $legacy }
    $receipt = Get-Content -Raw -Encoding UTF8 -LiteralPath (Join-Path $backup 'task-rollback.json') | ConvertFrom-Json
    $receipt.schema = $version
    $fields = @('target_sha256','recovery_scripts')
    if ($version -eq 1) { $fields += @('candidate_config','candidate_exe_sha256','candidate_manifest_sha256') }
    foreach ($field in $fields) { $receipt.PSObject.Properties.Remove($field) }
    [IO.File]::WriteAllText((Join-Path $legacy 'task-rollback.json'),($receipt | ConvertTo-Json -Depth 16),[Text.UTF8Encoding]::new($false))
    $preview = (& $tool -Restore -BackupDirectory $legacy -VerifierDirectory $oldRoot | Out-String) | ConvertFrom-Json
    if (@($preview).Count -ne 2) { throw "Receipt v$version must preview both task actions" }
    $checks++
}
# The captured kit must work after the entire generated candidate directory is taken offline.
$source = [IO.Path]::GetFullPath($newRoot)
$offline = [IO.Path]::GetFullPath((Join-Path $root 'offline-candidate'))
if ([IO.Path]::GetDirectoryName($source) -ine $root -or [IO.Path]::GetDirectoryName($offline) -ine $root) {
    throw 'Unexpected isolated package paths'
}
[IO.Directory]::Move($source,$offline)
$tool = Join-Path $backup 'scripts/kernel_task_rollback.ps1'
$overrideKey = 'DAILY_REPORT_PATHS__DB_DIR'
$oldOverride = [Environment]::GetEnvironmentVariable($overrideKey,'Process')
try {
    [Environment]::SetEnvironmentVariable($overrideKey,(Join-Path $root 'operator-shell-only'),'Process')
    $preview = (& $tool -Restore -BackupDirectory $backup | Out-String) | ConvertFrom-Json
    if (@($preview).Count -ne 2) { throw 'The offline rollback kit must preview both task actions' }
    $checks++
} finally {
    if ($null -eq $oldOverride) { Remove-Item -LiteralPath ("Env:" + $overrideKey) -ErrorAction SilentlyContinue }
    else { [Environment]::SetEnvironmentVariable($overrideKey,$oldOverride,'Process') }
}
if ($global:kernelV2RollbackTestEdits) { throw 'Preview modified the scheduler' }
$checks++
$global:kernelV2RollbackTestFailOn=$previousPlans[1].task_name
try { & $tool -Restore -Apply -BackupDirectory $backup | Out-Null; throw 'Expected simulated failure' } catch {
    if ($_.Exception.Message -notlike '*Injected action replacement failure*') { throw }
    $checks++
}
if (@($global:kernelV2RollbackTestStates.Values | Where-Object { $_ -ne 'Disabled' }).Count) { throw 'Partial restore left an enabled task' }
$checks++
$global:kernelV2RollbackTestFailOn=''
$readbackErrors = [ordered]@{
    replaced = 'Restored task failed readback'
    enabled = 'Task changed during final rollback readback'
}
foreach ($stage in $readbackErrors.Keys) {
    foreach ($fault in @('settings','action','security')) {
        $global:kernelV2RollbackTestStage = 'preflight'
        $global:kernelV2RollbackTestFaults = @{ $stage = $fault }
        $message = ''
        try { & $tool -Restore -Apply -BackupDirectory $backup | Out-Null } catch { $message = $_.Exception.Message }
        if ($message -cne $readbackErrors[$stage]) { throw "Expected $fault mismatch after $stage, got '$message'" }
        if (@($global:kernelV2RollbackTestStates.Values | Where-Object { $_ -ne 'Disabled' }).Count) {
            throw "Readback failure after $stage left an enabled task"
        }
        $checks++
    }
}
$global:kernelV2RollbackTestFaults = @{}
if (@(Get-ChildItem -LiteralPath $backup -Filter 'restore-*-completed.json').Count) { throw 'Failed restore recorded success' }
$checks++
& $tool -Restore -Apply -BackupDirectory $backup | Out-Null
foreach ($plan in $previousPlans) {
    if ($global:kernelV2RollbackTestStates[$plan.task_name] -ne 'Ready' -or @(Get-ReportTaskDifferences $plan $global:kernelV2RollbackTestDefinitions[$plan.task_name]).Count) { throw 'Original task did not recover' }
    $checks++
}
$priorEdits=$global:kernelV2RollbackTestEdits
[IO.File]::AppendAllText((Join-Path $backup 'daily.xml'),' ')
try { & $tool -Restore -Apply -BackupDirectory $backup | Out-Null; throw 'Expected corrupted backup rejection' } catch {
    if ($_.Exception.Message -notlike '*XML fingerprint changed*') { throw }
    $checks++
}
if ($global:kernelV2RollbackTestEdits -ne $priorEdits) { throw 'Corrupt receipt caused task modification' }
$checks++
[ordered]@{status='passed'; checks=$checks; real_task_writes=0; preview=$true; active_executable_unavailable=$true; partial_failure_disabled=$true; retry_restored=$true; corrupt_xml_rejected=$true} | ConvertTo-Json
