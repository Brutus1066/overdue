//! Windows Task Scheduler, read through PowerShell so that the field names do
//! not change with the language of Windows.

use crate::{Job, Scan, Status, ago, files, span};
use jiff::{SignedDuration, Timestamp, civil::DateTime, tz::TimeZone};
use serde::{Deserialize, Deserializer};

const QUERY: &str = r"
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
function When($d) { if ($d -and $d.Year -gt 2000) { $d.ToUniversalTime().ToString('o') } }
$me = [Security.Principal.WindowsIdentity]::GetCurrent()
$list = foreach ($t in Get-ScheduledTask) {
  $u = [string]$t.Principal.UserId
  # %LOCALAPPDATA% and the like mean other folders for another account.
  $mine = ($u -eq '') -or ($u -eq $me.User.Value) -or ($u -ieq $me.Name) -or ($u -ieq $env:USERNAME)
  $i = $null
  try { $i = $t | Get-ScheduledTaskInfo } catch {}
  [pscustomobject]@{
    path = $t.TaskPath
    name = $t.TaskName
    state = [string]$t.State
    read = [bool]$i
    last = if ($i) { When $i.LastRunTime } else { $null }
    next = if ($i) { When $i.NextRunTime } else { $null }
    result = if ($i) { [uint32]$i.LastTaskResult } else { 0 }
    catchup = [bool]$t.Settings.StartWhenAvailable
    triggers = @($t.Triggers | Where-Object { $_ } | ForEach-Object { [pscustomobject]@{
      kind = $_.CimClass.CimClassName
      enabled = [bool]$_.Enabled
      start = [string]$_.StartBoundary
      end = [string]$_.EndBoundary
      days = [int]$_.DaysInterval
      weeks = [int]$_.WeeksInterval
      every = [string]$_.Repetition.Interval
      during = [string]$_.Repetition.Duration
    } })
    actions = @($t.Actions | Where-Object { $_.Execute } | ForEach-Object { [pscustomobject]@{
      execute = if ($mine) { [Environment]::ExpandEnvironmentVariables($_.Execute) } else { $_.Execute }
      arguments = if ($mine) { [Environment]::ExpandEnvironmentVariables([string]$_.Arguments) } else { [string]$_.Arguments }
    } })
  }
}
ConvertTo-Json -InputObject @($list) -Depth 5 -Compress
";

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Task {
    pub path: String,
    pub name: String,
    pub state: String,
    /// False when Windows would not say how the task has been doing.
    pub read: bool,
    #[serde(deserialize_with = "stamp")]
    pub last: Option<Timestamp>,
    #[serde(deserialize_with = "stamp")]
    pub next: Option<Timestamp>,
    pub result: u32,
    /// "Run as soon as possible after a scheduled start is missed".
    pub catchup: bool,
    pub triggers: Vec<Trigger>,
    pub actions: Vec<Action>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Trigger {
    pub kind: String,
    pub enabled: bool,
    pub start: String,
    pub end: String,
    pub days: i32,
    pub weeks: i32,
    pub every: String,
    pub during: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Action {
    pub execute: String,
    pub arguments: String,
}

pub fn collect(system: bool, scan: &mut Scan) {
    // The full path, so that a powershell.exe lying in the current folder is never run.
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let mut shell = std::process::Command::new(format!(
        r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe"
    ));
    shell
        .args(["-NoProfile", "-NonInteractive", "-Command", QUERY])
        // Windows PowerShell started from PowerShell 7 inherits its module path and fails.
        .env_remove("PSModulePath");
    let tasks = crate::output(&mut shell)
        .and_then(|text| serde_json::from_str::<Vec<Task>>(&text).map_err(|e| e.to_string()));
    match tasks {
        Err(e) => scan.errors.push(format!("Task Scheduler: {e}")),
        Ok(tasks) => {
            let now = Timestamp::now();
            scan.jobs.extend(
                tasks
                    .iter()
                    // Windows' own tasks report errors all day that nobody can act on.
                    .filter(|t| system || !t.path.starts_with(r"\Microsoft\"))
                    .map(|t| judge(t, now)),
            );
        }
    }
}

pub fn judge(task: &Task, now: Timestamp) -> Job {
    let name = format!("{}{}", task.path.trim_start_matches('\\'), task.name);
    let mut job = Job::new(name, "Task Scheduler");
    job.command = task
        .actions
        .iter()
        .map(|a| format!("{} {}", a.execute, a.arguments).trim().to_string())
        .collect::<Vec<_>>()
        .join(" && ");
    job.last_run = task.last;
    job.next_run = task.next;

    if task.state == "Disabled" {
        job.status = Status::Off;
        return job;
    }

    for action in &task.actions {
        let program = action.execute.trim().trim_matches('"');
        if files::is_missing(program) && files::is_missing(&format!("{program}.exe")) {
            job.find(Status::Broken, format!("the program is gone: {program}"));
        }
        if let Some(script) = files::script_in(program, &files::words(&action.arguments))
            && files::is_missing(script)
        {
            job.find(Status::Broken, format!("the script is gone: {script}"));
        }
    }

    if !task.read {
        job.find(
            Status::Unknown,
            "Windows would not say how it has been doing",
        );
        return job;
    }

    // robocopy, the usual tool for backups, exits with 1 to 7 when it worked.
    let robocopy = job.command.to_ascii_lowercase().contains("robocopy") && task.result < 8;
    if task.last.is_some()
        && !robocopy
        && let Some(why) = failure(task.result)
    {
        job.find(Status::Failing, why);
    }

    if let Some(why) = lateness(task, now) {
        job.find(Status::Late, why);
        if !task.catchup && task.state != "Running" {
            job.reasons
                .push("it is not set to catch up on runs missed while the PC was off".into());
        }
    }
    job
}

/// What a "last run result" means, or `None` when it is not a failure.
pub fn failure(code: u32) -> Option<String> {
    let words = match code {
        // Success, ready, running, not yet run, queued, and "already running".
        0 | 0x41300 | 0x41301 | 0x41303 | 0x41325 | 0x8004_131F => return None,
        1 => "the last run ended with an error (exit code 1)",
        2 | 0x8007_0002 => "the last run could not find a file it needs (code 2)",
        3 | 0x8007_0003 => "the last run could not find a folder it needs (code 3)",
        5 | 0x8007_0005 => "the last run was refused access (code 5)",
        0x41306 => "the last run was stopped before it finished",
        0x8007_010B => "the folder it is set to start in is not valid",
        0x8007_042B => "the last run's program ended unexpectedly",
        0x8007_04DD => "it did not run because the user was not signed in",
        0x8007_052E => "the stored password no longer works",
        0x8007_10E0 => "Windows refused to start it (check its conditions and account)",
        0xC000_0005 => "the last run crashed (access violation)",
        0xC000_013A => "the last run was closed or interrupted",
        0xC000_0142 => "the last run's program could not start",
        n if n < 0x1_0000 => return Some(format!("the last run ended with exit code {n}")),
        n => return Some(format!("the last run failed with error 0x{n:08X}")),
    };
    Some(words.to_string())
}

/// Says why a task with a clock schedule should have run by now.
fn lateness(task: &Task, now: Timestamp) -> Option<String> {
    let grace = SignedDuration::from_hours(1);
    let running = task.state == "Running";
    if !running
        && let Some(next) = task.next
        && now.duration_since(next) > grace
    {
        return Some(format!("it was due {} and has not run", ago(next, now)));
    }
    // The tightest schedule decides.
    let (every, start) = task
        .triggers
        .iter()
        .filter(|t| t.enabled && time(&t.end).is_none_or(|end| end > now))
        .filter_map(|t| Some((period(t)?, time(&t.start)?)))
        .min_by_key(|(every, _)| *every)?;
    // Twice the period, so that one run skipped while the PC was off is no alarm.
    let allowed = every.checked_mul(2)?.checked_add(grace)?;
    if running {
        let last = task.last?;
        let busy = now.duration_since(last);
        return (busy > allowed).then(|| {
            format!(
                "it should run every {} but has been running for {}",
                span(every),
                span(busy)
            )
        });
    }
    match task.last {
        Some(last) if now.duration_since(last) > allowed && start < last => Some(format!(
            "it should run every {} but last ran {}",
            span(every),
            ago(last, now)
        )),
        None if now.duration_since(start) > allowed => Some(format!(
            "it should run every {} but has never run",
            span(every)
        )),
        _ => None,
    }
}

/// How often a trigger fires by the clock, if it is that kind of trigger.
fn period(trigger: &Trigger) -> Option<SignedDuration> {
    let days = |n: i32| SignedDuration::from_hours(24 * i64::from(n));
    let base = match trigger.kind.as_str() {
        "MSFT_TaskDailyTrigger" => Some(days(trigger.days.max(1))),
        "MSFT_TaskWeeklyTrigger" => Some(days(7 * trigger.weeks.max(1))),
        "MSFT_TaskTimeTrigger" => None,
        // Logon, startup, idle and event triggers have no timetable to be late for.
        _ => return None,
    };
    // A repetition that stops after a while says nothing about the gaps between.
    let repeat = trigger
        .during
        .is_empty()
        .then(|| duration(&trigger.every))
        .flatten();
    repeat.or(base)
}

fn duration(text: &str) -> Option<SignedDuration> {
    let d: SignedDuration = text.parse().ok()?;
    d.is_positive().then_some(d)
}

/// Reads a trigger boundary, which may or may not carry a time zone.
fn time(text: &str) -> Option<Timestamp> {
    text.parse().ok().or_else(|| {
        let local: DateTime = text.parse().ok()?;
        TimeZone::system().to_timestamp(local).ok()
    })
}

/// Windows PowerShell writes "no value" as `null` or as `{}`.
fn stamp<'de, D: Deserializer<'de>>(from: D) -> Result<Option<Timestamp>, D::Error> {
    let value = serde_json::Value::deserialize(from)?;
    Ok(value.as_str().and_then(|text| text.parse().ok()))
}
