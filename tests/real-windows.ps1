# Gives the real Task Scheduler some tasks and checks what overdue says about them.
# It does not clean up: only for a machine that is thrown away afterwards.
param([string]$overdue)
$ErrorActionPreference = 'Stop'
if ($env:CI -ne 'true') { throw 'only for a throwaway CI machine' }

$daily = New-ScheduledTaskTrigger -Daily -At 3am
$cmd = "$env:SystemRoot\System32\cmd.exe"
$fine = New-ScheduledTaskAction -Execute $cmd -Argument '/c exit 0'
$fails = New-ScheduledTaskAction -Execute $cmd -Argument '/c exit 7'
$gone = New-ScheduledTaskAction -Execute 'C:\no such\tool.exe'
$script = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument "-NoProfile -Command `"& 'C:\no such\job.ps1' -All`""
$recorded = New-ScheduledTaskAction -Execute (Resolve-Path $overdue).Path -Argument 'run --name real-run -- cmd /c "echo disk full& exit 3"'
$old = New-ScheduledTaskTrigger -Once -At (Get-Date).AddHours(-5)
Register-ScheduledTask real-fine -Trigger $daily -Action $fine | Out-Null
Register-ScheduledTask real-fails -Trigger $daily -Action $fails | Out-Null
Register-ScheduledTask real-run -Trigger $daily -Action $recorded | Out-Null
Register-ScheduledTask real-gone -Trigger $daily -Action $gone | Out-Null
Register-ScheduledTask real-script -Trigger $daily -Action $script | Out-Null
Register-ScheduledTask real-old -Trigger $old -Action $fine | Out-Null
Register-ScheduledTask real-off -Trigger $daily -Action $fine | Disable-ScheduledTask | Out-Null
'real-fine', 'real-fails', 'real-run' | ForEach-Object { Start-ScheduledTask $_ }
Start-Sleep 5

$scan = (& $overdue --json | Out-String) | ConvertFrom-Json
if ($LASTEXITCODE -ne 1) { throw "exit code $LASTEXITCODE" }
function Expect($name, $status, $reason) {
    $job = $scan.jobs | Where-Object name -eq $name
    "$($job.status) $($job.name): $($job.reasons -join '; ')"
    if ($job.status -ne $status -or ($job.reasons -join ';') -notlike "*$reason*") { throw "expected: $status ... $reason" }
}
Expect real-fine ok ''
Expect real-fails failing 'exit code 7'
Expect real-run failing 'exit code 3 after'
Expect real-run failing 'disk full'
Expect real-gone broken 'the program is gone: C:\no such\tool.exe'
Expect real-script broken 'the script is gone: C:\no such\job.ps1'
# made after its time: nobody can say it was missed
Expect real-old ok ''
Expect real-off off ''
if ($scan.errors) { throw "$($scan.errors)" }
# the older way of asking has the same tasks
$ours = @($scan.jobs | Where-Object source -eq 'Task Scheduler').Count
$theirs = @(Get-ScheduledTask | Where-Object TaskPath -notlike '\Microsoft\*').Count
if ($ours -ne $theirs) { throw "$ours tasks, but Windows has $theirs" }
"$ours tasks, as many as Windows has"
# not the 1 that overdue ended with
exit 0
