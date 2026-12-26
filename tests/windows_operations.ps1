[CmdletBinding()]
param([string]$Program = (Join-Path $PSScriptRoot '../rust/target/debug/ai-daily-report.exe'), [string]$OutputDirectory = (Join-Path $PSScriptRoot '../.artifacts/rust-migration/windows-operations'))
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
. (Join-Path $repo 'scripts/daily_task_common.ps1')
$root = [IO.Path]::GetFullPath($OutputDirectory)
if (Test-Path -LiteralPath $root) { throw 'Use a fresh isolated output directory' }
[IO.Directory]::CreateDirectory((Join-Path $root 'config')) | Out-Null
[IO.Directory]::CreateDirectory((Join-Path $root 'work')) | Out-Null
$unicodeWork = 'work-'+[char]0x5DE5+[char]0x4F5C
$work = (Join-Path $root $unicodeWork).Replace('\','/')
[IO.Directory]::CreateDirectory($work) | Out-Null
$data = (Join-Path $root 'data').Replace('\','/')
$settings = "paths:`n  work_dir: '$work'`n  data_dir: '$data'`n  db_dir: '$data/db'`n  reports_dir: '$data/reports'`nschedule:`n  task_name: 'Rust isolated contract test'`nllm:`n  context_window_tokens: 100000`n  verified_max_output_tokens: 8192`n"
[IO.File]::WriteAllText((Join-Path $root 'config/settings.yaml'), $settings, [Text.UTF8Encoding]::new($false))
$savedEncoding = [Console]::OutputEncoding
try {
    [Console]::OutputEncoding = [Text.Encoding]::GetEncoding(936)
    $plan = Get-ReportTaskPlan -ProjectRoot (Split-Path -Parent $Program) -ConfigDirectory (Join-Path $root 'config')
    $encodingRestored = [Console]::OutputEncoding.CodePage -eq 936
}
finally { [Console]::OutputEncoding = $savedEncoding }
$script:checks = 0
function Assert-Test([bool]$Condition, [string]$Message) { if (-not $Condition) { throw $Message }; $script:checks++ }
Assert-Test ($plan.work_dir.Replace('\','/') -ceq $work) 'Task plan corrupted a Unicode work path under CP936'
Assert-Test $encodingRestored 'Task plan did not restore the caller console encoding'
& {
    # Exercise both switch directions without calling a model or touching live settings.
    $folder = Join-Path $root 'service-preview'
    [IO.Directory]::CreateDirectory($folder) | Out-Null
    $utf8 = [Text.UTF8Encoding]::new($false)
    [IO.File]::WriteAllText((Join-Path $folder 'settings.yaml'), $settings, $utf8)
    $profiles = Get-Content -LiteralPath (Join-Path $repo 'scripts/model-services.example.json') -Raw -Encoding UTF8 | ConvertFrom-Json
    $file = Join-Path $folder 'model-services.json'
    [IO.File]::WriteAllText($file, ($profiles | ConvertTo-Json -Depth 12), $utf8)
    $service = Join-Path $repo 'scripts/set_model_service.ps1'
    $mode = [Environment]::GetEnvironmentVariable('DAILY_REPORT_LLM__LOCAL_MAGPIE', 'Process')
    $preview = & $service -Program $Program -ConfigDirectory $folder -Service magpie | ConvertFrom-Json
    Assert-Test ($preview.model -ceq 'bochu/deepseek-flash' -and -not $preview.credential_present -and $preview.model_calls -eq 0) 'Magpie preview should be local and offline'
    $overlay = Join-Path $folder 'settings.windows.yaml'
    [IO.File]::WriteAllText($overlay, ($profiles.magpie | ConvertTo-Json -Depth 12), $utf8)
    $preview = & $service -Program $Program -ConfigDirectory $folder -Service codex | ConvertFrom-Json
    Assert-Test ($preview.model -ceq $profiles.codex.llm.model_id -and $preview.provider -ceq 'openai' -and -not $preview.credential_present -and $preview.model_calls -eq 0) 'Codex preview must override DeepSeek parameters without a key or a call'
    Assert-Test ([object]::Equals($mode, [Environment]::GetEnvironmentVariable('DAILY_REPORT_LLM__LOCAL_MAGPIE', 'Process'))) 'Service preview left a process override behind'
    $preview = & $service -Program $Program -ConfigDirectory $folder -Service company | ConvertFrom-Json
    Assert-Test ($preview.model -ceq $profiles.company.llm.model_id -and $preview.model_calls -eq 0) 'Company preview inherited local Magpie mode'
    $profiles.magpie.llm.PSObject.Properties.Remove('local_magpie')
    [IO.File]::WriteAllText($file, ($profiles | ConvertTo-Json -Depth 12), $utf8)
    $rejected = $false
    try { & $service -Program $Program -ConfigDirectory $folder -Service magpie | Out-Null } catch { $rejected = $_.Exception.Message -eq 'MODEL_SERVICE_MAGPIE_REQUIRED' }
    Assert-Test $rejected 'Magpie profile without opt-in was accepted'
}
$dailyFields = (ConvertFrom-ReportTaskXml -Xml $plan.xml).Fields
Assert-Test ($dailyFields['calendar_count'] -eq 1) 'Personal daily plan must have one calendar trigger'
Assert-Test ($dailyFields['calendar_times'] -eq '09:00') ('Daily trigger times: ' + $dailyFields['calendar_times'])
# Windows omits default-valued elements on export; the comparison must accept that for every trigger.
$normalizedDailyXml = $plan.xml -replace '(<StartBoundary>[^<]+</StartBoundary>)<Enabled>true</Enabled>', '$1'
Assert-Test (@(Get-ReportTaskDifferences -Plan $plan -Xml $normalizedDailyXml).Count -eq 0) 'Windows omission of calendar trigger defaults was rejected'
# All scheduler calls are local function doubles. No task is registered on Windows.
$script:task = $null
$script:taskXml = ''
$script:registered = 0
$script:disabled = 0
$script:badReadback = $false
$script:afterRegister = ''
$script:readbackFault = ''
$script:taskReads = 0
function Get-ScheduledTask {
    param($TaskPath,$TaskName)
    if (-not $TaskName) {
        $script:taskReads++
        if ($null -ne $script:task) { $script:task }
    }
}
function Get-ScheduledTaskInfo { param($TaskName) }
function Export-ScheduledTask {
    param($TaskName,$TaskPath)
    $fault = $script:readbackFault
    $script:readbackFault = ''
    if ($fault -eq 'export') { throw 'injected export failure' }
    if ($fault -eq 'xml') { return '<invalid' }
    if ($fault -eq 'earlier') { return $script:taskXml.Replace('2001-01-02T','2001-01-01T') }
    $script:taskXml
}
function Register-ScheduledTask { param($TaskName,$TaskPath,$Xml,[switch]$Force)
    $script:registered++; $script:task = [pscustomobject]@{ TaskName = $TaskName }; $script:taskXml = $Xml
    if ($script:badReadback) { $script:taskXml = $Xml.Replace('IgnoreNew','Parallel') }
    $script:readbackFault = $script:afterRegister
}
function Disable-ScheduledTask { param($TaskName,$TaskPath) $script:disabled++ }
function Unregister-ScheduledTask { param($TaskName,$TaskPath,[switch]$Confirm) $script:task = $null }

$prefix = 'Local\AIDailyReportTaskTest-' + [Guid]::NewGuid().ToString('N')
$ready = [Threading.EventWaitHandle]::new($false, 'ManualReset', "$prefix-ready")
$finish = [Threading.EventWaitHandle]::new($false, 'ManualReset', "$prefix-finish")
$fixture = @{
    common = Join-Path $repo 'scripts/daily_task_common.ps1'
    prefix = $prefix
    plan = @{
        owner_marker = $plan.owner_marker
        task_path = $plan.task_path
        user_sid = $plan.user_sid
        project_root = Join-Path $root 'previous-release'
        config_dir = Join-Path $root 'previous-config'
        task_name = $plan.task_name + ' Health'
        kind = 'health'
    }
}
$payload = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes(($fixture | ConvertTo-Json -Compress)))
$ownerScript = @'
$fixture = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($payload)) | ConvertFrom-Json
. $fixture.common
$ready = [Threading.EventWaitHandle]::OpenExisting($fixture.prefix + '-ready')
$finish = [Threading.EventWaitHandle]::OpenExisting($fixture.prefix + '-finish')
$mutex = Enter-ReportTaskMaintenance -Plan $fixture.plan
$null = $ready.Set()
if (-not $finish.WaitOne(30000)) { exit 1 }
# Exit with the mutex still owned.
exit 0
'@
$command = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes("`$payload = '$payload'`n$ownerScript"))
$owner = $null
# Keep the mutex alive after the owner exits so the next waiter sees abandonment.
$keeper = Enter-ReportTaskMaintenance -Plan $plan
try {
    $keeper.ReleaseMutex()
    $windowsPowerShell = Join-Path $env:SystemRoot 'System32/WindowsPowerShell/v1.0/powershell.exe'
    $ownerArguments = '-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-EncodedCommand', $command
    $owner = Start-Process -FilePath $windowsPowerShell -ArgumentList $ownerArguments -WindowStyle Hidden -PassThru
    Assert-Test ($ready.WaitOne(10000)) 'Maintenance owner did not acquire the lock'
    $readsBefore = $script:taskReads
    $message = ''
    try { Install-ReportDailyTask -Plan $plan -Apply | Out-Null } catch { $message = $_.Exception.Message }
    Assert-Test (
        $message -eq 'TASK_MAINTENANCE_BUSY' -and $script:taskReads -eq $readsBefore -and $script:registered -eq 0
    ) 'Apply did not reject the previous package before reading tasks'
    $preview = Install-ReportDailyTask -Plan $plan
    Assert-Test ($preview.Action -eq 'create' -and -not $preview.Applied -and $script:registered -eq 0) 'Preview failed while maintenance was locked'

    $script:task = [pscustomobject]@{ TaskName = $plan.task_name }
    $script:taskXml = $plan.xml.Replace($plan.owner_marker, 'other-owner')
    $null = $finish.Set()
    Assert-Test ($owner.WaitForExit(10000) -and $owner.ExitCode -eq 0) 'Maintenance owner did not exit'
    $message = ''
    try { Install-ReportDailyTask -Plan $plan -Apply | Out-Null } catch { $message = $_.Exception.Message }
    Assert-Test (
        $message -eq 'TASK_NAME_BELONGS_TO_ANOTHER_PROJECT' -and $script:registered -eq 0
    ) 'Apply failed to acquire the abandoned mutex and check the current task owner'
    $script:task = $null
    $script:taskXml = ''
}
finally {
    $null = $finish.Set()
    if ($null -ne $owner) {
        $null = $owner.WaitForExit(10000)
        $owner.Dispose()
    }
    $keeper.Dispose()
    $finish.Dispose()
    $ready.Dispose()
}

$plan.credential_present = $false
$blocked = $false
try { Install-ReportDailyTask -Plan $plan -Apply | Out-Null } catch { $blocked = $_.Exception.Message -eq 'TASK_CREDENTIAL_NOT_VISIBLE' }
Assert-Test $blocked 'Missing credential was not blocked'
$magpiePlan = $plan | ConvertTo-Json -Depth 20 | ConvertFrom-Json
$magpiePlan.llm = [pscustomobject]@{local_magpie=$true;provider='deepseek';model_id='bochu/deepseek-flash'}
$magpiePlan.endpoint = 'http://127.0.0.1:3425/v1/chat/completions'
Assert-Test (Test-ReportModelAccessConfigured $magpiePlan) 'Local Magpie needs no upstream key'
$magpiePlan.llm.model_id = 'codex/gpt-6.2-sol'
Assert-Test (-not (Test-ReportModelAccessConfigured $magpiePlan)) 'Codex must use the OpenAI provider'
$magpiePlan.llm.provider = 'openai'
Assert-Test (Test-ReportModelAccessConfigured $magpiePlan) 'Local Codex needs no upstream key'
$magpiePlan.llm.model_id = 'codex/../other'
Assert-Test (-not (Test-ReportModelAccessConfigured $magpiePlan)) 'Codex model id must be a single name'
$magpiePlan.llm.model_id = 'codex/gpt-6.2-sol'
$magpiePlan.credential_present = $true
Assert-Test (-not (Test-ReportModelAccessConfigured $magpiePlan)) 'Magpie must not inherit an upstream key'
$magpiePlan.credential_present = $false
$magpiePlan.model_check_verified = $false
$blocked = $false
try { Install-ReportDailyTask -Plan $magpiePlan -Apply | Out-Null } catch { $blocked = $_.Exception.Message -eq 'TASK_MODEL_ACCEPTANCE_REQUIRED' }
Assert-Test ($blocked -and $script:registered -eq 0) 'Magpie cannot skip the audited model check'
$magpiePlan.endpoint = 'https://example.org/v1/chat/completions'
Assert-Test (-not (Test-ReportModelAccessConfigured $magpiePlan)) 'A remote endpoint must not use Magpie authentication'
$plan.credential_present = $true
$plan.model_check_verified = $true
$result = Install-ReportDailyTask -Plan $plan -Apply
Assert-Test ($result.Action -eq 'registered' -and $script:registered -eq 1) 'Registration contract failed'
$result = Install-ReportDailyTask -Plan $plan -Apply
Assert-Test ($result.Action -eq 'unchanged' -and $script:registered -eq 1) 'Repeated registration was not idempotent'
$script:taskXml = $normalizedDailyXml
& {
    $parseTask = ${function:ConvertFrom-ReportTaskXml}
    $parsed = [Collections.Generic.List[string]]::new()
    function ConvertFrom-ReportTaskXml {
        param($Xml)
        $parsed.Add($Xml)
        & $parseTask -Xml $Xml
    }
    $preview = Install-ReportDailyTask -Plan $plan
    Assert-Test ($parsed.Count -eq 2 -and $parsed[0] -ceq $normalizedDailyXml -and $parsed[1] -ceq $plan.xml -and
        $preview.Differences.Count -eq 0) 'The existing and planned definitions must each be parsed once'
}
& {
    $inspector = Join-Path $repo 'scripts/check_daily_task.ps1'
    $inspection = @{ ProjectRoot = Split-Path -Parent $Program; ConfigDirectory = Join-Path $root 'config' }
    $inspected = [pscustomobject]@{ TaskName = $plan.task_name; State = 'Ready'; Xml = $normalizedDailyXml }
    function Get-ScheduledTask { param($TaskPath) $inspected }
    function Export-ScheduledTask { param($TaskName,$TaskPath) $inspected.Xml }
    function Get-ScheduledTaskInfo {
        param($TaskName,$TaskPath)
        [pscustomobject]@{ NextRunTime = [datetime]'2026-12-13'; LastRunTime = [datetime]'2026-12-12';
            LastTaskResult = 0; NumberOfMissedRuns = 0 }
    }
    $inspectionResult = (& $inspector @inspection | Out-String) | ConvertFrom-Json
    Assert-Test ($LASTEXITCODE -eq 0 -and $inspectionResult.MatchesPlan -and $inspectionResult.Differences.Count -eq 0) 'Inspector rejected equivalent XML'
    $inspected.Xml = $plan.xml.Replace('IgnoreNew','Parallel')
    $inspectionResult = (& $inspector @inspection | Out-String) | ConvertFrom-Json
    Assert-Test ($LASTEXITCODE -eq 1 -and -not $inspectionResult.MatchesPlan -and $inspectionResult.Differences.Count -eq 1 -and
        $inspectionResult.Differences[0].Field -ceq '/t:Task/t:Settings/t:MultipleInstancesPolicy') 'Inspector lost the task difference'
    $inspected.Xml = $plan.xml.Replace($plan.owner_marker, 'other-owner')
    $blocked = $false
    try { & $inspector @inspection | Out-Null } catch { $blocked = $_.Exception.Message -ceq 'TASK_NAME_BELONGS_TO_ANOTHER_PROJECT' }
    Assert-Test $blocked 'Inspector compared a foreign task'
}
$script:taskXml = $plan.xml.Replace($plan.owner_marker, 'other-owner')
$blocked = $false
try { Remove-ReportDailyTask -Plan $plan -Apply | Out-Null } catch { $blocked = $_.Exception.Message -eq 'TASK_NAME_BELONGS_TO_ANOTHER_PROJECT' }
Assert-Test $blocked 'Foreign task was accepted'
$script:taskXml = $plan.xml.Replace('IgnoreNew','Parallel'); $script:badReadback = $true
$blocked = $false
try { Install-ReportDailyTask -Plan $plan -Apply | Out-Null } catch { $blocked = $_.Exception.Message -eq 'TASK_READBACK_MISMATCH_DISABLED' }
Assert-Test ($blocked -and $script:disabled -eq 1) 'Mismatched readback was not disabled'
$backupDir = Join-Path $plan.data_dir 'task_backups'
$script:badReadback = $false
foreach ($fault in @('export','xml')) {
    $oldXml = $plan.xml.Replace('IgnoreNew','Parallel') + "<!-- $fault -->"
    $script:taskXml = $oldXml
    $script:afterRegister = $fault
    $before = @(Get-ChildItem -LiteralPath $backupDir -File).FullName
    $disabledBefore = $script:disabled
    $message = ''
    try { Install-ReportDailyTask -Plan $plan -Apply | Out-Null } catch { $message = $_.Exception.Message }
    $backup = @(Get-ChildItem -LiteralPath $backupDir -File | Where-Object { $before -notcontains $_.FullName })
    Assert-Test ($message -like 'TASK_READBACK_FAILED_DISABLED:*' -and $script:disabled -eq ($disabledBefore + 1)) "Registered task survived $fault readback failure"
    Assert-Test ($backup.Count -eq 1 -and [IO.File]::ReadAllText($backup[0].FullName) -ceq $oldXml -and $message.Contains($backup[0].FullName)) "Old task XML was not retained after $fault"
}
$script:afterRegister = ''
$script:taskXml = $plan.xml; Remove-ReportDailyTask -Plan $plan -Apply | Out-Null
Assert-Test ($null -eq $script:task) 'Owned task removal failed'
$pointer = Join-Path $root 'current.json'
$database = Join-Path $root 'retained-database.sqlite3'; [IO.File]::WriteAllText($database,'retained data')
$hash = (Get-FileHash -LiteralPath $database).Hash
$pointerScript = Join-Path $repo 'scripts/update_release_pointer.ps1'
& $pointerScript -Mode Switch -PointerPath $pointer -ReleaseVersion old -ScannerDatabasePath shared/data/db/old.sqlite3 -Apply | Out-Null
$firstPointerHash = (Get-FileHash -LiteralPath $pointer -Algorithm SHA256).Hash
& $pointerScript -Mode Switch -PointerPath $pointer -ReleaseVersion new -ScannerDatabasePath shared/data/db/scan_index_rust_v3.sqlite3 -Apply | Out-Null
& $pointerScript -Mode Rollback -PointerPath $pointer -Apply | Out-Null
$result = Get-Content -LiteralPath $pointer -Raw -Encoding UTF8 | ConvertFrom-Json
Assert-Test ($result.current.release_version -eq 'old' -and $result.previous.release_version -eq 'new') 'Rollback did not swap pointers'
Assert-Test ((Get-FileHash -LiteralPath $database).Hash -eq $hash) 'Rollback changed database bytes'
$unsafe = $false
try { & $pointerScript -Mode Switch -PointerPath $pointer -ReleaseVersion x -ScannerDatabasePath shared/data/db/../../outside.sqlite3 -Apply | Out-Null } catch { $unsafe = $true }
Assert-Test $unsafe 'Pointer path escape was accepted'
. (Join-Path $repo 'scripts/release_common.ps1')
$backupHashes = @(Get-ChildItem -LiteralPath $root -File -Filter 'current.json.*.bak' | ForEach-Object { (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash })
Assert-Test ($backupHashes.Count -eq 2 -and $backupHashes -ccontains $firstPointerHash) 'Pointer backups must preserve the previous bytes'
$pointerHash = (Get-FileHash -LiteralPath $pointer -Algorithm SHA256).Hash
$rejected = $false
try { Write-ReleaseJson $pointer @{} ('0' * 64) } catch { $rejected = $_.Exception.Message -ceq 'Existing file changed' }
Assert-Test ($rejected -and (Get-FileHash -LiteralPath $pointer -Algorithm SHA256).Hash -ceq $pointerHash) 'A stale hash must preserve the pointer'
Assert-Test (@(Get-ChildItem -LiteralPath $root -File -Filter '.release-*.tmp').Count -eq 0) 'A rejected pointer update left a temporary file'
Assert-Test (Test-ReleaseVersion ('A' + ('x' * 124) + '._-')) '128-character release version was rejected'
foreach ($version in @('.', '..', 'a/b', "a`n", ('x' * 129))) {
    Assert-Test (-not (Test-ReleaseVersion $version)) 'Unsafe release version was accepted'
}
$healthPlan = Get-ReportTaskPlan -ProjectRoot (Split-Path -Parent $Program) -ConfigDirectory (Join-Path $root 'config') -Kind health
Assert-Test ($healthPlan.kind -eq 'health') 'Health plan kind missing'
Assert-Test ($healthPlan.task_name -like '* Health') 'Health task name missing'
function Assert-TestContext($Primary, $Peer, [bool]$Expected, [string]$Case) {
    function Get-ScheduledTask { param($TaskPath) [pscustomobject]@{ TaskName = $Peer.task_name } }
    function Export-ScheduledTask { param($TaskName,$TaskPath) $Peer.xml }
    function Get-ReportTaskPlan { param($ProjectRoot,$ConfigDirectory,$Kind) $Peer }
    $matched = $true
    try { Assert-ReportTaskContext -Plan $Primary } catch {
        if ($_.Exception.Message -notlike 'TASK_EXECUTION_CONTEXT_MISMATCH:*') { throw }
        $matched = $false
    }
    Assert-Test ($matched -eq $Expected) $Case
}
$storage = 'db_dir','index_db_path','log_dir'
& {
    function Get-ScheduledTask {
        [CmdletBinding()]
        param($TaskPath)
        Write-Error 'simulated scheduler read failure'
    }
    $blocked = $false
    try { Assert-ReportTaskContext -Plan $plan } catch {
        $blocked = $_.Exception.Message -like '*simulated scheduler read failure*'
    }
    Assert-Test $blocked 'A failed scheduler enumeration must stop context validation'
}
Assert-TestContext $plan $healthPlan $true 'Matching task paths were rejected'
foreach ($field in $storage + 'reports_dir' + 'processing_dir') {
    $changed = $healthPlan.PSObject.Copy()
    $changed.$field = Join-Path $root "different-$field"
    Assert-TestContext $plan $changed $false "Task context ignored $field"
}
$legacy = $healthPlan.PSObject.Copy()
foreach ($field in $storage) { $legacy.PSObject.Properties.Remove($field) }
Assert-TestContext $plan $legacy $true 'Previous health package rejected for shared config'
Assert-TestContext $legacy $plan $true 'Previous package rejected when checking the other direction'
$legacyMoved = $legacy.PSObject.Copy()
$legacyMoved.reports_dir = Join-Path $root 'other-reports'
Assert-TestContext $plan $legacyMoved $false 'Shared config masked a different previous output directory'
$legacy.config_dir = Join-Path $root 'other-config'
Assert-TestContext $plan $legacy $false 'Missing legacy paths accepted across configurations'
$partial = $healthPlan.PSObject.Copy()
$partial.PSObject.Properties.Remove('index_db_path')
Assert-TestContext $plan $partial $false 'Incomplete current plan treated as a previous package'
$partial = $healthPlan.PSObject.Copy()
$partial.log_dir = ''
Assert-TestContext $plan $partial $false 'An empty log directory was accepted'
$same = $healthPlan.PSObject.Copy()
$same.db_dir = $same.db_dir.ToUpperInvariant().Replace('/','\') + '\'
Assert-TestContext $plan $same $true 'Windows path spelling changed the task context'
$healthFields = (ConvertFrom-ReportTaskXml -Xml $healthPlan.xml).Fields
Assert-Test ($healthFields['calendar_times'] -eq '11:00;23:00') ('Health trigger times: ' + $healthFields['calendar_times'])
Assert-Test ($healthFields['/t:Task/t:Settings/t:StartWhenAvailable'] -eq 'true') 'Health task must catch up after a missed schedule'
function New-TestCalendarTrigger([string]$Start, [int]$Days = 1) {
    $boundary = if ($Start) { "<StartBoundary>$Start</StartBoundary>" } else { '' }
    "<CalendarTrigger>$boundary<ScheduleByDay><DaysInterval>$Days</DaysInterval></ScheduleByDay></CalendarTrigger>"
}
function Compare-TestCalendars([string[]]$Planned, [string[]]$Readback) {
    $xml = '<Task xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task"><Triggers>{0}</Triggers></Task>'
    Get-ReportTaskDifferences -Plan @{ xml = ($xml -f ($Planned -join '')) } -Xml ($xml -f ($Readback -join ''))
}
$morning = New-TestCalendarTrigger '2026-12-06T11:00:00+08:00'
$evening = New-TestCalendarTrigger '2026-12-06T23:00:00+08:00'
$earlyMorning = $morning.Replace('12-06', '12-05')
$lateMorning = $morning.Replace('12-06', '12-07')
$lateEvening = $evening.Replace('12-06', '12-07')
$pair = @($morning, $evening)
foreach ($setting in 'RunOnlyIfIdle','RunOnlyIfNetworkAvailable') {
    foreach ($value in 'false','0',' false ',' 0 ','true','1') {
        $xml = $plan.xml.Replace('</Settings>', "<$setting>$value</$setting></Settings>")
        $diff = @(Get-ReportTaskDifferences -Plan $plan -Xml $xml)
        if ($value.Trim() -in 'false','0') {
            Assert-Test ($diff.Count -eq 0) "Default $setting=$value changed the task"
        } else {
            Assert-Test ($diff.Count -eq 1 -and $diff[0].Field -ceq "/t:Task/t:Settings/t:$setting") "Missed $setting=$value"
        }
    }
}
foreach ($zero in 'PT0S','P0D','PT0H0M0S') {
    $normal = $evening.Replace('</CalendarTrigger>', "<RandomDelay>$zero</RandomDelay></CalendarTrigger>")
    Assert-Test (@(Compare-TestCalendars $pair @($normal, $morning)).Count -eq 0) "Zero delay $zero changed the schedule"
}
$delayed = $evening.Replace('</CalendarTrigger>', '<RandomDelay>PT15M</RandomDelay></CalendarTrigger>')
$diff = @(Compare-TestCalendars $pair @($delayed, $morning))
Assert-Test ($diff.Count -eq 1 -and $diff[0].Field -ceq 'calendar_signatures') 'Evening random delay missed'
Assert-Test (@(Compare-TestCalendars @($delayed) @($delayed.Replace('PT15M','PT900S'))).Count -eq 0) 'Equivalent delays differ'
$movedDelay = $morning.Replace('</CalendarTrigger>', '<RandomDelay>PT15M</RandomDelay></CalendarTrigger>')
Assert-Test (@(Compare-TestCalendars @($morning,$delayed) @($evening,$movedDelay)).Count -eq 1) 'Delay lost its trigger'
$duplicate = $delayed.Replace('<RandomDelay>', '<RandomDelay>PT0S</RandomDelay><RandomDelay>')
$rejected = $false
try { Compare-TestCalendars $pair @($morning,$duplicate) | Out-Null } catch { $rejected = $_.Exception.Message -eq 'TASK_RANDOM_DELAY_DUPLICATE' }
Assert-Test $rejected 'An extra zero delay masked a later delay'
foreach ($invalid in '', 'later') {
    $rejected = $false
    try { Compare-TestCalendars $pair @($morning,$delayed.Replace('PT15M',$invalid)) | Out-Null } catch {
        $rejected = $_.Exception.GetBaseException() -is [FormatException]
    }
    Assert-Test $rejected 'Invalid random delay silently became a default'
}
$differences = @(Compare-TestCalendars $pair @($earlyMorning, $lateEvening))
Assert-Test ($differences.Count -eq 1 -and $differences[0].Field -ceq 'calendar_dates' -and
    $differences[0].Actual -ceq '2026-12-05;2026-12-07' -and $differences[0].Expected -ceq '2026-12-06') 'An earlier morning masked a late evening'
Assert-Test (@(Compare-TestCalendars $pair @($evening, $earlyMorning)).Count -eq 0) 'Earlier starts and reordered triggers must match'
$west = New-TestCalendarTrigger '2026-12-05T22:00:00-05:00'
$east = New-TestCalendarTrigger '2026-12-07T01:00:00+10:00'
Assert-Test (@(Compare-TestCalendars $pair @($east, $west)).Count -eq 0) 'Equivalent offsets must use the Shanghai date and time'

# Same time, different recurrences: swapping just their dates must still be detected.
$alternates = @(
    (New-TestCalendarTrigger '2026-12-07T11:00:00+08:00' 2),
    $lateMorning.Replace('<ScheduleByDay>', '<Repetition><Interval>PT15M</Interval><Duration>PT1H</Duration></Repetition><ScheduleByDay>')
)
foreach ($alternate in $alternates) {
    $differences = @(Compare-TestCalendars @($earlyMorning, $alternate) @($alternate.Replace('12-07', '12-05'), $lateMorning))
    Assert-Test ($differences.Count -eq 1 -and $differences[0].Field -ceq 'calendar_dates' -and
        $differences[0].Actual -ceq $differences[0].Expected) 'Dates must follow their recurrence even when the displayed date sets match'
}
$differences = @(Compare-TestCalendars $pair @($morning, $morning))
Assert-Test (($differences.Field -join ',') -ceq 'calendar_times,calendar_signatures') 'A duplicate morning must not replace the evening trigger'
$duplicates = @($earlyMorning, $earlyMorning, $lateMorning)
Assert-Test (@(Compare-TestCalendars $duplicates @($lateMorning, $earlyMorning, $earlyMorning)).Count -eq 0) 'Duplicate definitions are interchangeable in XML order'
$differences = @(Compare-TestCalendars $duplicates @($earlyMorning, $lateMorning, $lateMorning))
Assert-Test ($differences.Count -eq 1 -and $differences[0].Field -ceq 'calendar_dates') 'Each duplicate needs a distinct planned start'

$noStart = New-TestCalendarTrigger ''
Assert-Test (@(Compare-TestCalendars @($noStart) @($noStart)).Count -eq 0) 'Two absent boundaries must retain their existing comparison'
$differences = @(Compare-TestCalendars @($morning) @($noStart))
Assert-Test (($differences.Field -join ',') -ceq 'calendar_times,calendar_dates,calendar_signatures') 'A missing boundary changed the existing diagnostics'
foreach ($badStart in @('', 'not-a-date')) {
    $badXml = $morning.Replace('2026-12-06T11:00:00+08:00', $badStart)
    $invalidDate = $false
    try { Compare-TestCalendars @($morning) @($badXml) | Out-Null } catch {
        $invalidDate = $_.Exception.GetBaseException() -is [FormatException] -and
            $_.FullyQualifiedErrorId -ceq 'FormatException,Microsoft.PowerShell.Commands.ForEachObjectCommand'
    }
    Assert-Test $invalidDate 'An empty or invalid boundary must raise the date parse error'
}
$missedHealthXml = $healthPlan.xml.Replace('<StartWhenAvailable>true</StartWhenAvailable>', '')
Assert-Test (@(Get-ReportTaskDifferences -Plan $healthPlan -Xml $missedHealthXml).Count -eq 1) 'Health readback must detect a missing catch-up setting'
Assert-Test ($healthFields['/t:Task/t:Actions/t:Exec/t:Command'] -match 'powershell') 'Health action must use PowerShell'
Assert-Test ($healthFields['/t:Task/t:Actions/t:Exec/t:Arguments'] -match 'health_notify.ps1') 'Health action must call health_notify.ps1'
$script:task = $null; $script:taskXml = ''; $script:registered = 0; $script:badReadback = $false
Install-ReportDailyTask -Plan $healthPlan -Apply | Out-Null
Assert-Test ($script:registered -eq 1) 'Health task registration failed without credential check'
$oldAction = $healthPlan.xml.Replace('health_notify.ps1','previous_notify.ps1')
$oldSchedule = $oldAction -replace '<StartBoundary>\d{4}-\d\d-\d\dT','<StartBoundary>2001-01-02T'
foreach ($mismatch in @($oldSchedule.Replace('T11:00:00','T10:00:00'), $oldSchedule.Replace('2001-01-02T','2099-01-02T'))) {
    $script:taskXml = $mismatch
    $result = Install-ReportDailyTask -Plan $healthPlan -Apply
    Assert-Test ($result.Applied -and $script:taskXml -ceq $healthPlan.xml) 'A changed schedule or future start must be repaired with the new plan'
}
# An earlier date passes regular calendar matching, but would break a captured rollback.
$script:taskXml = $oldSchedule
$script:afterRegister = 'earlier'
$disabledBefore = $script:disabled
$message = ''
try { Install-ReportDailyTask -Plan $healthPlan -Apply | Out-Null } catch { $message = $_.Exception.Message }
$script:afterRegister = ''
Assert-Test ($message -ceq 'TASK_READBACK_MISMATCH_DISABLED' -and $script:disabled -eq ($disabledBefore + 1)) 'Installer accepted a changed start date after an action-only upgrade'
$healthConfig = Join-Path $root 'health-config'
[IO.Directory]::CreateDirectory($healthConfig) | Out-Null
$healthWork = (Join-Path $root 'work').Replace('\','/')
$healthData = (Join-Path $root 'health-data').Replace('\','/')
[IO.File]::WriteAllText((Join-Path $healthConfig 'settings.yaml'), "paths:`n  work_dir: '$healthWork'`n  data_dir: '$healthData'`n  reports_dir: '$healthData/reports'`n  db_dir: '$healthData/db'`n  log_dir: '$healthData/logs'`n", [Text.UTF8Encoding]::new($false))
$healthScript = Join-Path $repo 'scripts/health_notify.ps1'
$summary = (& $healthScript -Program $Program -ConfigDirectory $healthConfig -NoNotify | Out-String) | ConvertFrom-Json
$healthFile = $summary.health_file
Assert-Test (Test-Path -LiteralPath $healthFile) 'Health file was not written'
$healthJson = Get-Content -LiteralPath $healthFile -Raw -Encoding UTF8 | ConvertFrom-Json
Assert-Test ($healthJson.status -ne 'healthy') 'Empty data directory should not be healthy'
Assert-Test (@($healthJson.tasks).Count -eq 2) 'Health report must include two task readbacks'
$healthState = Join-Path $healthData 'logs/health-notify-state.json'
Assert-Test (Test-Path -LiteralPath $healthState) 'Health notify state was not written'
Assert-Test (@($healthJson.checks | Where-Object { $_.level -ne 'ok' }).Count -gt 0) 'Health report should list failing checks'
& $healthScript -Program $Program -ConfigDirectory $healthConfig -NoNotify | Out-Null
$healthJson2 = Get-Content -LiteralPath $healthFile -Raw -Encoding UTF8 | ConvertFrom-Json
Assert-Test (@($healthJson2.tasks).Count -eq 2) 'Repeated health run must stay readable'
[ordered]@{ status = 'passed'; scheduler = 'function doubles only'; real_tasks_changed = 0; checks = $script:checks; pointer_rollback_preserved_data = $true } | ConvertTo-Json | Tee-Object -FilePath (Join-Path $root 'result.json')
exit 0
