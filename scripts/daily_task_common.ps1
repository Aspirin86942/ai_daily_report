#Requires -Version 5.1
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Get-ReportTaskPlan {
    param([string]$ProjectRoot, [string]$ConfigDirectory, [ValidateSet("daily", "health")][string]$Kind = "daily")
    $root = (Resolve-Path -LiteralPath $ProjectRoot).Path
    $program = Join-Path $root 'ai-daily-report.exe'
    if (-not $ConfigDirectory) { $ConfigDirectory = Join-Path $root 'config' }
    $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    # A Windows GUI-subsystem executable needs a pipeline for PowerShell to
    # wait for completion and capture its output and exit code.
    $previousEncoding = [Console]::OutputEncoding
    try {
        [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
        $text = & $program --config-dir $ConfigDirectory task plan --sid $sid --kind $Kind | Out-String
    }
    finally { [Console]::OutputEncoding = $previousEncoding }
    if ($LASTEXITCODE -ne 0) { throw 'TASK_PLAN_FAILED' }
    return ($text | ConvertFrom-Json)
}

function Test-ReportLocalMagpie($Plan) {
    # Only the explicitly configured local Magpie route uses app-managed credentials.
    return (-not $Plan.credential_present -and $Plan.PSObject.Properties['llm'] -and $Plan.llm.PSObject.Properties['local_magpie'] -and
        $Plan.llm.local_magpie -is [bool] -and $Plan.llm.local_magpie -and
        (($Plan.llm.provider -ceq 'deepseek' -and $Plan.llm.model_id -clike 'bochu/deepseek*') -or
         ($Plan.llm.provider -ceq 'openai' -and $Plan.llm.model_id -cmatch '\Acodex/[a-zA-Z0-9][a-zA-Z0-9._-]*\z')) -and
        $Plan.endpoint -ceq 'http://127.0.0.1:3425/v1/chat/completions')
}

function Test-ReportModelAccessConfigured($Plan) {
    if ($Plan.PSObject.Properties['llm'] -and $Plan.llm.PSObject.Properties['local_magpie'] -and $Plan.llm.local_magpie) {
        return Test-ReportLocalMagpie $Plan
    }
    return $Plan.credential_present
}

function Test-ReportTaskPaths($Plan, $Other) {
    $shared = 'processing_dir', 'reports_dir'
    $storage = 'db_dir', 'index_db_path', 'log_dir'
    $compare = $storage
    foreach ($item in $Plan, $Other) {
        $present = @($storage | Where-Object { $item.PSObject.Properties[$_] })
        if ($present.Count -eq 0) { $compare = 'config_dir' }
        elseif ($present.Count -ne $storage.Count) { return $false }
        foreach ($key in $shared + $present + 'config_dir') {
            if (-not $item.PSObject.Properties[$key] -or $item.$key -isnot [string] -or
                [string]::IsNullOrWhiteSpace($item.$key)) { return $false }
        }
    }
    foreach ($key in $shared + $compare) {
        if ($Plan.$key.Replace('/','\').TrimEnd('\') -ine $Other.$key.Replace('/','\').TrimEnd('\')) { return $false }
    }
    return $true
}

function Assert-ReportTaskContext {
    param($Plan)
    if (-not $Plan.PSObject.Properties['execution_scope']) { return }
    $names = @(Get-ScheduledTask -TaskPath $Plan.task_path -ErrorAction Stop | Select-Object -ExpandProperty TaskName)
    foreach ($kind in 'daily', 'health') {
        $name = $Plan.base_task_name
        if ($kind -eq 'health') { $name += ' Health' }
        if ($name -eq $Plan.task_name -or $name -notin $names) { continue }
        $xml = Export-ScheduledTask -TaskName $name -TaskPath $Plan.task_path -ErrorAction Stop
        $fields = (ConvertFrom-ReportTaskXml -Xml $xml).Fields
        $arguments = $fields['/t:Task/t:Actions/t:Exec/t:Arguments']
        $root = $fields['/t:Task/t:Actions/t:Exec/t:WorkingDirectory']
        if ($arguments -notmatch '(?:--config-dir|-ConfigDirectory)\s+"([^"]+)"') { throw 'TASK_CONTEXT_UNVERIFIABLE' }
        $other = Get-ReportTaskPlan -ProjectRoot $root -ConfigDirectory $Matches[1] -Kind $kind
        if (-not $other.PSObject.Properties['execution_scope'] -or
            $other.execution_scope -cne $Plan.execution_scope -or
            $other.report_profile -cne $Plan.report_profile -or
            -not (Test-ReportTaskPaths $Plan $other)) {
            throw "TASK_EXECUTION_CONTEXT_MISMATCH: $name"
        }
    }
}

function ConvertFrom-ReportTaskXml {
    param([xml]$Xml)
    $ns = [Xml.XmlNamespaceManager]::new($Xml.NameTable)
    $ns.AddNamespace('t', 'http://schemas.microsoft.com/windows/2004/02/mit/task')
    $paths = @(
        '/t:Task/t:RegistrationInfo/t:Description', '/t:Task/t:Principals/t:Principal/t:UserId',
        '/t:Task/t:Principals/t:Principal/t:LogonType', '/t:Task/t:Principals/t:Principal/t:RunLevel',
        '/t:Task/t:Actions/t:Exec/t:Command', '/t:Task/t:Actions/t:Exec/t:Arguments',
        '/t:Task/t:Actions/t:Exec/t:WorkingDirectory', '/t:Task/t:Settings/t:MultipleInstancesPolicy',
        '/t:Task/t:Settings/t:DisallowStartIfOnBatteries', '/t:Task/t:Settings/t:StopIfGoingOnBatteries',
        '/t:Task/t:Settings/t:StartWhenAvailable', '/t:Task/t:Settings/t:WakeToRun',
        '/t:Task/t:Settings/t:RunOnlyIfIdle', '/t:Task/t:Settings/t:RunOnlyIfNetworkAvailable',
        '/t:Task/t:Settings/t:Enabled',
        '/t:Task/t:Settings/t:AllowStartOnDemand', '/t:Task/t:Settings/t:ExecutionTimeLimit',
        '/t:Task/t:Settings/t:RestartOnFailure/t:Interval', '/t:Task/t:Settings/t:RestartOnFailure/t:Count',
        '/t:Task/t:Triggers/t:CalendarTrigger/t:Repetition/t:Interval',
        '/t:Task/t:Triggers/t:CalendarTrigger/t:Repetition/t:Duration',
        '/t:Task/t:Triggers/t:CalendarTrigger/t:Repetition/t:StopAtDurationEnd',
        '/t:Task/t:Triggers/t:LogonTrigger/t:Enabled', '/t:Task/t:Triggers/t:LogonTrigger/t:UserId',
        '/t:Task/t:Triggers/t:LogonTrigger/t:Delay'
    )
    $fields = [ordered]@{}
    # Windows omits XML elements whose values equal the Task Scheduler defaults.
    $defaults = @{
        '/t:Task/t:Principals/t:Principal/t:RunLevel' = 'LeastPrivilege'
        '/t:Task/t:Settings/t:WakeToRun' = 'false'
        '/t:Task/t:Settings/t:RunOnlyIfIdle' = 'false'
        '/t:Task/t:Settings/t:RunOnlyIfNetworkAvailable' = 'false'
        '/t:Task/t:Settings/t:AllowStartOnDemand' = 'true'
        '/t:Task/t:Settings/t:Enabled' = 'true'
        '/t:Task/t:Triggers/t:CalendarTrigger/t:Repetition/t:StopAtDurationEnd' = 'false'
        '/t:Task/t:Triggers/t:LogonTrigger/t:Enabled' = 'true'
    }
    foreach ($path in $paths) {
        $nodes = @($Xml.SelectNodes($path, $ns))
        $value = if ($nodes.Count -eq 1) { $nodes[0].InnerText } else { '' }
        if ($path.StartsWith('/t:Task/t:Settings/t:RunOnlyIf') -and $nodes.Count -eq 1) {
            $value = [Xml.XmlConvert]::ToString([Xml.XmlConvert]::ToBoolean($value.Trim()))
        }
        $parentPath = $path.Substring(0, $path.LastIndexOf('/'))
        if ($nodes.Count -eq 0 -and $defaults.ContainsKey($path) -and
            $null -ne $Xml.SelectSingleNode($parentPath, $ns)) {
            $value = $defaults[$path]
        }
        if ($path.EndsWith('/t:UserId') -and $value -and $value -notmatch '^S-\d-') {
            try {
                $value = [Security.Principal.NTAccount]::new($value).Translate([Security.Principal.SecurityIdentifier]).Value
            } catch [Security.Principal.IdentityNotMappedException] {
                # An unresolved account remains unequal; never accept it as the requested user.
            }
        }
        $fields[$path] = $value
    }
    $fields['action_count'] = @($Xml.SelectNodes('/t:Task/t:Actions/*', $ns)).Count
    $fields['trigger_count'] = @($Xml.SelectNodes('/t:Task/t:Triggers/*', $ns)).Count
    $calendar = @($Xml.SelectNodes('/t:Task/t:Triggers/t:CalendarTrigger', $ns) | ForEach-Object {
        $trigger = $_
        $boundary = $trigger.SelectSingleNode('t:StartBoundary', $ns)
        $start = if ($null -ne $boundary) {
            ([DateTimeOffset]::Parse($boundary.InnerText)).ToOffset([TimeSpan]::FromHours(8))
        }
        $values = [ordered]@{
            StartBoundary = if ($null -eq $start) { '' } else { $start.ToString('HH:mm:ss.fffffff') }
        }
        $delay = $trigger.SelectNodes('t:RandomDelay', $ns)
        if ($delay.Count -gt 1) { throw 'TASK_RANDOM_DELAY_DUPLICATE' }
        if ($delay.Count) {
            $ticks = [Xml.XmlConvert]::ToTimeSpan($delay[0].InnerText).Ticks
            if ($ticks) { $values['RandomDelay'] = $ticks }
        }
        foreach ($path in @('Enabled','EndBoundary','ExecutionTimeLimit','ScheduleByDay/DaysInterval','ScheduleByWeek/WeeksInterval','Repetition/Interval','Repetition/Duration','Repetition/StopAtDurationEnd')) {
            $xpath = (($path.Split('/') | ForEach-Object { 't:' + $_ }) -join '/')
            $node = $trigger.SelectSingleNode($xpath, $ns)
            $value = if ($null -eq $node) { '' } else { $node.InnerText }
            if ($path -eq 'Enabled' -and -not $value) { $value = 'true' }
            if ($path -eq 'ScheduleByDay/DaysInterval' -and -not $value -and $trigger.SelectSingleNode('t:ScheduleByDay',$ns)) { $value = '1' }
            if ($path -eq 'ScheduleByWeek/WeeksInterval' -and -not $value -and $trigger.SelectSingleNode('t:ScheduleByWeek',$ns)) { $value = '1' }
            if ($path -eq 'Repetition/StopAtDurationEnd' -and -not $value -and $trigger.SelectSingleNode('t:Repetition',$ns)) { $value = 'false' }
            $values[$path] = $value
        }
        $values['recurrence'] = (@($trigger.ChildNodes | Where-Object { $_.LocalName.StartsWith('ScheduleBy') } | ForEach-Object { $_.LocalName }) | Sort-Object) -join ','
        $values['weekdays'] = (@($trigger.SelectNodes('t:ScheduleByWeek/t:DaysOfWeek/*',$ns) | ForEach-Object { $_.LocalName }) | Sort-Object) -join ','
        [pscustomobject]@{
            Start = $start
            Days = if ($values['ScheduleByDay/DaysInterval']) { $values['ScheduleByDay/DaysInterval'] } else { '1' }
            Enabled = $values['Enabled']
            Signature = ($values | ConvertTo-Json -Compress)
        }
    })
    $fields['calendar_count'] = $calendar.Count
    $fields['calendar_times'] = (($calendar | ForEach-Object {
        if ($null -eq $_.Start) { '' } else { $_.Start.ToString('HH:mm') }
    }) | Sort-Object) -join ';'
    $fields['calendar_days'] = ($calendar | ForEach-Object { $_.Days } | Sort-Object) -join ';'
    $fields['calendar_dates'] = (($calendar | ForEach-Object {
        if ($null -eq $_.Start) { '' } else { $_.Start.ToString('yyyy-MM-dd') }
    }) | Sort-Object -Unique) -join ';'
    $fields['calendar_enabled'] = if (@($calendar | Where-Object { $_.Enabled -ne 'true' }).Count) { 'false' } else { 'true' }
    $fields['calendar_signatures'] = ($calendar | ForEach-Object { $_.Signature } | Sort-Object) -join ';'
    return [pscustomobject]@{ Fields = $fields; Calendar = $calendar }
}

function Assert-ReportTaskOwned {
    param($Plan, $Actual)
    if ($Actual.Fields['/t:Task/t:RegistrationInfo/t:Description'] -cne $Plan.owner_marker) {
        throw 'TASK_NAME_BELONGS_TO_ANOTHER_PROJECT'
    }
}

function Test-ReportTaskCalendarDates {
    param($Actual, $Expected)
    if ($Actual.Fields['calendar_signatures'] -cne $Expected.Fields['calendar_signatures']) {
        # Changed definitions already have their own differences. Preserve their date diagnostic.
        $actualDates = $Actual.Fields['calendar_dates']
        $expectedDates = $Expected.Fields['calendar_dates']
        return $actualDates -ceq $expectedDates -or ($actualDates -and $actualDates -cle $expectedDates)
    }
    # Match time and recurrence first. For identical definitions pair starts earliest to earliest.
    $actualTriggers = @($Actual.Calendar | Sort-Object -Property Signature, Start -CaseSensitive)
    $expectedTriggers = @($Expected.Calendar | Sort-Object -Property Signature, Start -CaseSensitive)
    for ($i = 0; $i -lt $actualTriggers.Count; $i++) {
        if ($actualTriggers[$i].Start -gt $expectedTriggers[$i].Start) { return $false }
    }
    return $true
}

function Get-ReportTaskDifferences {
    param($Plan, [string]$Xml, [switch]$RequireOwned)
    $actual = ConvertFrom-ReportTaskXml -Xml $Xml
    if ($RequireOwned) { Assert-ReportTaskOwned -Plan $Plan -Actual $actual }
    $expected = ConvertFrom-ReportTaskXml -Xml $Plan.xml
    $differences = @()
    foreach ($key in $expected.Fields.Keys) {
        $matchesPlan = if ($key -eq 'calendar_dates') {
            Test-ReportTaskCalendarDates -Actual $actual -Expected $expected
        } else {
            [string]$actual.Fields[$key] -ceq [string]$expected.Fields[$key]
        }
        if (-not $matchesPlan) {
            $differences += [pscustomobject]@{ Field = $key; Actual = $actual.Fields[$key]; Expected = $expected.Fields[$key] }
        }
    }
    return $differences
}

function Get-ExistingReportTask {
    param($Plan)
    # Enumerating an exact task folder avoids suppressing access/service errors.
    $tasks = @(Get-ScheduledTask -TaskPath $Plan.task_path | Where-Object { $_.TaskName -ceq $Plan.task_name })
    if ($tasks.Count -gt 1) { throw 'TASK_IDENTITY_AMBIGUOUS' }
    if ($tasks.Count -eq 0) { return $null }
    return $tasks[0]
}

function Enter-ReportTaskMaintenance {
    param($Plan)
    # Daily and Health share this identity across releases and Windows sessions.
    $identity = @($Plan.owner_marker, $Plan.task_path, $Plan.user_sid) -join "`n"
    $sha256 = [Security.Cryptography.SHA256]::Create()
    try {
        $hash = [BitConverter]::ToString($sha256.ComputeHash([Text.Encoding]::UTF8.GetBytes($identity))).Replace('-', '')
    }
    finally { $sha256.Dispose() }

    $mutex = [Threading.Mutex]::new($false, "Global\AIDailyReportTaskMaintenance-$hash")
    try {
        if (-not $mutex.WaitOne(0)) { throw 'TASK_MAINTENANCE_BUSY' }
    }
    catch [Threading.AbandonedMutexException] {
        # WaitOne transfers ownership to this thread before throwing.
    }
    catch {
        $mutex.Dispose()
        throw
    }
    return $mutex
}

# Installation and rollback must agree on the static definition. Only the
# registration timestamp and task enabled flag can vary during rollback.
function Get-ReportTaskDefinition([xml]$doc) {
    $ns = [Xml.XmlNamespaceManager]::new($doc.NameTable)
    $ns.AddNamespace('t', $doc.DocumentElement.NamespaceURI)
    $actions = @($doc.SelectNodes('/t:Task/t:Actions/*', $ns))
    if ($actions.Count -ne 1 -or $actions[0].LocalName -cne 'Exec') { throw 'Expected one executable action' }
    $exec = $actions[0]
    $action = [ordered]@{ Execute=[string]$exec.Command; Argument=[string]$exec.Arguments; WorkingDirectory=[string]$exec.WorkingDirectory }
    $null = $exec.ParentNode.RemoveChild($exec)
    foreach ($xpath in @('/t:Task/t:RegistrationInfo/t:Date','/t:Task/t:Settings/t:Enabled')) {
        $node = $doc.SelectSingleNode($xpath,$ns)
        if ($node) { $null = $node.ParentNode.RemoveChild($node) }
    }
    return [pscustomobject]@{ Action=$action; StaticXml=$doc.OuterXml }
}

function Get-ReportTaskActionUpdate {
    param([xml]$Installed, [xml]$Planned)
    # A new plan starts today. Rollback requires the original trigger boundaries
    # and all other static settings, including Windows-normalized defaults.
    $ns = [Xml.XmlNamespaceManager]::new($Installed.NameTable)
    $ns.AddNamespace('t', 'http://schemas.microsoft.com/windows/2004/02/mit/task')
    $path = '/t:Task/t:Actions/t:Exec'
    $current = $Installed.SelectSingleNode($path, $ns)
    if ($null -eq $current) { return $null }
    $next = $Installed.ImportNode($Planned.SelectSingleNode($path, $ns), $true)
    $null = $current.ParentNode.ReplaceChild($next, $current)
    return $Installed.OuterXml
}

function Install-ReportDailyTask {
    param($Plan, [switch]$Apply)
    $maintenance = if ($Apply) { Enter-ReportTaskMaintenance -Plan $Plan }
    try {
        if ($Apply) { Assert-ReportTaskContext -Plan $Plan }
        $existing = Get-ExistingReportTask -Plan $Plan
        $oldXml = $null
        $actionUpdate = $null
        $differences = @()
        if ($null -ne $existing) {
            $oldXml = Export-ScheduledTask -TaskName $Plan.task_name -TaskPath $Plan.task_path
            $differences = @(Get-ReportTaskDifferences -Plan $Plan -Xml $oldXml -RequireOwned)
            if ($differences.Count -and -not ($differences | Where-Object { $_.Field -cnotlike '/t:Task/t:Actions/t:Exec/*' })) {
                $actionUpdate = Get-ReportTaskActionUpdate -Installed $oldXml -Planned $Plan.xml
            }
        }
        if ($actionUpdate) {
            # Preview, registration and readback must use the same effective definition.
            $Plan = $Plan.PSObject.Copy()
            $Plan.xml = $actionUpdate
        }
        if (-not $Apply) {
            return [pscustomobject]@{ Action = $(if ($null -eq $existing) { 'create' } else { 'update-or-reuse' });
                Applied = $false; TaskName = $Plan.task_name; Plan = $Plan; Differences = $differences }
        }
        $health = $Plan.PSObject.Properties.Name -contains 'kind' -and $Plan.kind -eq 'health'
        if (-not $health) {
            if (-not (Test-ReportModelAccessConfigured $Plan)) { throw 'TASK_CREDENTIAL_NOT_VISIBLE' }
            if (-not $Plan.capabilities_configured -or -not $Plan.model_check_verified) { throw 'TASK_MODEL_ACCEPTANCE_REQUIRED' }
        }
        if ($null -ne $existing -and $differences.Count -eq 0) {
            return [pscustomobject]@{ Action = 'unchanged'; Applied = $false; TaskName = $Plan.task_name }
        }
        $backup = $null
        if ($oldXml) {
            $backupDirectory = Join-Path $Plan.data_dir 'task_backups'
            [IO.Directory]::CreateDirectory($backupDirectory) | Out-Null
            $backup = Join-Path $backupDirectory ('task-' + [Guid]::NewGuid().ToString('N') + '.xml')
            [IO.File]::WriteAllText($backup, $oldXml, [Text.UTF8Encoding]::new($false))
        }
        Register-ScheduledTask -TaskName $Plan.task_name -TaskPath $Plan.task_path -Xml $Plan.xml -Force | Out-Null
        try {
            $readback = Export-ScheduledTask -TaskName $Plan.task_name -TaskPath $Plan.task_path -ErrorAction Stop
            if (@(Get-ReportTaskDifferences -Plan $Plan -Xml $readback).Count) { throw 'TASK_READBACK_MISMATCH' }
            if ($actionUpdate -and (Get-ReportTaskDefinition $readback).StaticXml -cne (Get-ReportTaskDefinition $actionUpdate).StaticXml) {
                throw 'TASK_READBACK_MISMATCH'
            }
        }
        catch {
            $reason = $_.Exception.Message
            try { Disable-ScheduledTask -TaskName $Plan.task_name -TaskPath $Plan.task_path -ErrorAction Stop | Out-Null }
            catch { throw "TASK_READBACK_DISABLE_FAILED: $reason; $($_.Exception.Message); backup=$backup" }
            if ($reason -eq 'TASK_READBACK_MISMATCH') { throw 'TASK_READBACK_MISMATCH_DISABLED' }
            throw "TASK_READBACK_FAILED_DISABLED: $reason; backup=$backup"
        }
        return [pscustomobject]@{ Action = 'registered'; Applied = $true; TaskName = $Plan.task_name; Backup = $backup }
    }
    finally {
        if ($null -ne $maintenance) {
            try { $maintenance.ReleaseMutex() }
            finally { $maintenance.Dispose() }
        }
    }
}

function Remove-ReportDailyTask {
    param($Plan, [switch]$Apply)
    $existing = Get-ExistingReportTask -Plan $Plan
    if ($null -eq $existing) { return [pscustomobject]@{ Action = 'absent'; Applied = $false } }
    $xml = Export-ScheduledTask -TaskName $Plan.task_name -TaskPath $Plan.task_path
    Assert-ReportTaskOwned -Plan $Plan -Actual (ConvertFrom-ReportTaskXml -Xml $xml)
    if ($Apply) {
        Unregister-ScheduledTask -TaskName $Plan.task_name -TaskPath $Plan.task_path -Confirm:$false
    }
    return [pscustomobject]@{ Action = 'remove-task-only'; Applied = [bool]$Apply; TaskName = $Plan.task_name }
}
