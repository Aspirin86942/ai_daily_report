[CmdletBinding()]
param([Parameter(Mandatory=$true)][string]$OutputDirectory)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$root = [IO.Path]::GetFullPath($OutputDirectory)
if (Test-Path -LiteralPath $root) { throw 'Use a fresh isolated output directory' }
[IO.Directory]::CreateDirectory($root) | Out-Null
$utf8 = [Text.UTF8Encoding]::new($false)
$scriptPath = Join-Path $PSScriptRoot '../scripts/health_notify.ps1'
$stub = Join-Path $root 'stub.ps1'
$body = @'
param()
$out = $args[[Array]::IndexOf($args, '--output') + 1]
$config = $args[[Array]::IndexOf($args, '--config-dir') + 1]
$report = [ordered]@{
    status='healthy'; target_date='2026-10-26'; checks=@()
    task_names=@{daily='Scan Probe';health='Scan Probe Health'}
    log_dir=$config; generated_at='2026-10-27T01:00:00Z'
}
$json = $report | ConvertTo-Json -Depth 10
[IO.File]::WriteAllText($out,$json,[Text.UTF8Encoding]::new($false))
$path = Join-Path $config 'health-2026-10-27.json'
[IO.File]::WriteAllText($path,$json,[Text.UTF8Encoding]::new($false))
if ($probe.Hold) {
    if ($probe.State) { $path = Join-Path $config 'health-notify-state.json' }
    $probe.Reader = [IO.File]::Open($path, 'Open', 'Read', 'ReadWrite')
}
exit 0
'@
[IO.File]::WriteAllText($stub,$body,$utf8)
$probe = @{ Hold=$false; State=$false; Reader=$null; Change=$false; Persistent=$false; Waits=0 }
$global:scanProbeStates = @{'Scan Probe'='Ready';'Scan Probe Health'='Running'}
function Get-ScheduledTask([string]$TaskName) {
    if ($global:scanProbeStates.ContainsKey($TaskName)) { [pscustomobject]@{ State=$global:scanProbeStates[$TaskName] } }
}
function Get-ScheduledTaskInfo([string]$TaskName) {
    [pscustomobject]@{LastTaskResult=0;NextRunTime=[datetime]'2026-10-28T09:00:00'}
}
$checks = 0
function Check([bool]$Pass,[string]$Message) { if (-not $Pass) { throw $Message }; $script:checks++ }
$summary = (& $scriptPath -Program $stub -ConfigDirectory $root -NoNotify | Out-String) | ConvertFrom-Json
Check ($LASTEXITCODE -eq 0) 'Daily and health tasks must pass'
Check (@($summary.anomalies).Count -eq 0) 'Unexpected disabled-task warning'
$readback = [IO.File]::ReadAllText($summary.health_file,$utf8) | ConvertFrom-Json
Check (@($readback.tasks).Count -eq 2) 'Only two task readbacks are required'
$global:scanProbeStates['Scan Probe'] = 'Disabled'
$summary = (& $scriptPath -Program $stub -ConfigDirectory $root -NoNotify | Out-String) | ConvertFrom-Json
Check ($LASTEXITCODE -eq 1) 'Disabled daily task must warn'
Check (@($summary.anomalies) -contains 'TASK_DISABLED:Scan Probe') 'Disabled daily task was not identified'
$global:scanProbeStates.Remove('Scan Probe')
$summary = (& $scriptPath -Program $stub -ConfigDirectory $root -NoNotify | Out-String) | ConvertFrom-Json
Check ($LASTEXITCODE -eq 1) 'Missing daily task must warn'

# A reader without delete sharing keeps the first atomic replacement from succeeding.
function Start-Sleep([int]$Milliseconds) {
    if ($null -eq $probe.Reader) {
        Microsoft.PowerShell.Utility\Start-Sleep -Milliseconds $Milliseconds
        return
    }
    $probe.Waits++
    if ($probe.Persistent) {
        if ($probe.Waits -gt 3) { throw 'Replacement exceeded its retry budget' }
        return
    }
    $path = $probe.Reader.Name
    $probe.Reader.Dispose()
    $probe.Reader = $null
    if ($probe.Change) { [IO.File]::WriteAllText($path, '{"newer":true}', $utf8) }
}
$probe.Hold = $true
try {
    $global:scanProbeStates['Scan Probe'] = 'Disabled'
    $probe.State = $true
    $summary = (& $scriptPath -Program $stub -ConfigDirectory $root -NoNotify | Out-String) | ConvertFrom-Json
    Check ($LASTEXITCODE -eq 1 -and $null -eq $probe.Reader) 'Temporary state lock must not become a notification failure'
    $probe.State = $false
    $global:scanProbeStates.Remove('Scan Probe')
    $summary = (& $scriptPath -Program $stub -ConfigDirectory $root -NoNotify | Out-String) | ConvertFrom-Json
    Check ($LASTEXITCODE -eq 1 -and $null -eq $probe.Reader) 'Transient reader must release without masking a missing task'
    $probe.Change = $true
    $changed = $false
    try { & $scriptPath -Program $stub -ConfigDirectory $root -NoNotify | Out-Null }
    catch { if ($_.Exception.Message -ne 'HEALTH_FILE_CHANGED') { throw }; $changed = $true }
    Check ($changed -and [IO.File]::ReadAllText($summary.health_file, $utf8) -ceq '{"newer":true}') 'Retry must preserve the later file'
    $probe.Persistent = $true
    $probe.Waits = 0
    $denied = $false
    try { & $scriptPath -Program $stub -ConfigDirectory $root -NoNotify | Out-Null }
    catch [IO.IOException] { $denied = $true }
    Check ($denied -and $probe.Waits -eq 3) 'Persistent denial must propagate after three bounded waits'
    $native = [IO.File]::ReadAllText($summary.health_file, $utf8) | ConvertFrom-Json
    Check ($native.status -eq 'healthy' -and $native.PSObject.Properties.Name -notcontains 'tasks') 'Persistent denial must keep the native result'
    Check (@(Get-ChildItem -LiteralPath $root -Filter '*.tmp' -Force).Count -eq 0) 'Replacement leaked a temporary file'
} finally {
    if ($null -ne $probe.Reader) { $probe.Reader.Dispose() }
}
[ordered]@{status='passed';checks=$checks;production_tasks_changed=0} | ConvertTo-Json
exit 0
