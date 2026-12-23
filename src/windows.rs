//! Windows Task Scheduler, read through PowerShell from the scheduler's own interface. The
//! XML of a task has the same names in every language of Windows, and knows monthly
//! timetables, which `Get-ScheduledTask` leaves out.

use crate::{Job, Scan, Status, ago, files, interval, span};
use jiff::civil::{Date, DateTime, Weekday};
use jiff::fmt::temporal::Pieces;
use jiff::{SignedDuration, Timestamp, ToSpan, tz::TimeZone};
use serde::{Deserialize, Deserializer};

const QUERY: &str = r"
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
function When($d) { if ($d -and $d.Year -gt 2000) { $d.ToUniversalTime().ToString('o') } }
function Names($n) { if ($n) { @($n.ChildNodes | ForEach-Object { $_.LocalName }) } else { @() } }
function Texts($n) { if ($n) { @($n.ChildNodes | ForEach-Object { $_.InnerText }) } else { @() } }
$me = [Security.Principal.WindowsIdentity]::GetCurrent()
$everywhere = '(?i)%(SystemRoot|windir|SystemDrive|ProgramFiles|ProgramFiles\(x86\)|ProgramData)%'
$expand = { param($m) [Environment]::ExpandEnvironmentVariables($m.Value) }
$service = New-Object -ComObject Schedule.Service
$service.Connect()
$folders = New-Object Collections.Queue
$folders.Enqueue($service.GetFolder('\'))
$list = while ($folders.Count) {
  $folder = $folders.Dequeue()
  try { foreach ($f in $folder.GetFolders(0)) { if ($system -or $f.Path -ne '\Microsoft') { $folders.Enqueue($f) } } } catch {}
  try { $tasks = @($folder.GetTasks(1)) } catch { $tasks = @() }
  foreach ($t in $tasks) {
    $x = $null
    $changed = $null
    try { $changed = [IO.File]::GetLastWriteTime($env:SystemRoot + '\System32\Tasks' + $t.Path) } catch {}
    try { $x = ([xml]$t.Xml).Task } catch {}
    # %LOCALAPPDATA% and the like mean other folders for another account.
    $u = [string]$x.Principals.Principal.UserId
    $mine = ($u -eq '') -or ($u -eq $me.User.Value) -or ($u -ieq $me.Name) -or ($u -ieq $env:USERNAME)
    $fill = { param($s) if ($mine) { [Environment]::ExpandEnvironmentVariables([string]$s) } else { [regex]::Replace([string]$s, $everywhere, $expand) } }
    [pscustomobject]@{
      path = $t.Path.Substring(0, $t.Path.Length - $t.Name.Length)
      name = $t.Name
      enabled = [bool]$t.Enabled
      running = ($t.State -eq 4)
      read = [bool]$x
      last = When $t.LastRunTime
      next = When $t.NextRunTime
      result = [uint32]('0x{0:X8}' -f $t.LastTaskResult)
      changed = When $changed
      catchup = ($x.Settings.StartWhenAvailable -eq 'true')
      triggers = @($x.Triggers.ChildNodes | Where-Object { $_.LocalName -like '*Trigger' } | ForEach-Object {
        $by = $_.ChildNodes | Where-Object { $_.LocalName -like 'ScheduleBy*' } | Select-Object -First 1
        [pscustomobject]@{
          kind = if ($by) { $by.LocalName } else { $_.LocalName }
          enabled = ($_.Enabled -ne 'false')
          start = [string]$_.StartBoundary
          end = [string]$_.EndBoundary
          days = [string]$by.DaysInterval
          weeks = [string]$by.WeeksInterval
          weekdays = @(Names $by.DaysOfWeek)
          months = @(Names $by.Months)
          month_days = @(Texts $by.DaysOfMonth)
          month_weeks = @(Texts $by.Weeks)
          every = [string]$_.Repetition.Interval
          during = [string]$_.Repetition.Duration
        }
      })
      actions = @($x.Actions.ChildNodes | Where-Object { $_.LocalName -eq 'Exec' } | ForEach-Object { [pscustomobject]@{
        execute = & $fill $_.Command
        arguments = & $fill $_.Arguments
        folder = & $fill $_.WorkingDirectory
      } })
    }
  }
}
ConvertTo-Json -InputObject @($list) -Depth 5 -Compress
";

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Task {
    pub path: String,
    pub name: String,
    pub enabled: bool,
    pub running: bool,
    /// False when Windows would not show how the task is set up.
    pub read: bool,
    #[serde(deserialize_with = "stamp")]
    pub last: Option<Timestamp>,
    #[serde(deserialize_with = "stamp")]
    pub next: Option<Timestamp>,
    pub result: u32,
    /// When its settings were last changed. It cannot be late for a time before that.
    #[serde(deserialize_with = "stamp")]
    pub changed: Option<Timestamp>,
    /// "Run as soon as possible after a scheduled start is missed".
    pub catchup: bool,
    pub triggers: Vec<Trigger>,
    pub actions: Vec<Action>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Trigger {
    /// `TimeTrigger`, `LogonTrigger` and so on, or for a calendar `ScheduleByWeek` and so on.
    pub kind: String,
    pub enabled: bool,
    pub start: String,
    pub end: String,
    pub days: String,
    pub weeks: String,
    pub weekdays: Vec<String>,
    pub months: Vec<String>,
    /// `1` to `31`, or `Last`.
    pub month_days: Vec<String>,
    /// `1` to `4`, or `Last`.
    pub month_weeks: Vec<String>,
    pub every: String,
    pub during: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Action {
    pub execute: String,
    pub arguments: String,
    /// The folder it starts in.
    pub folder: String,
}

pub fn collect(system: bool, scan: &mut Scan) {
    // The full path, so that a powershell.exe lying in the current folder is never run.
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    // Windows' own tasks report errors all day that nobody can act on.
    let query = format!("$system = ${system}\n{QUERY}");
    let mut shell = std::process::Command::new(format!(
        r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe"
    ));
    shell
        .args(["-NoProfile", "-NonInteractive", "-Command", &query])
        // Windows PowerShell started from PowerShell 7 inherits its module path and fails.
        .env_remove("PSModulePath");
    let tasks = crate::output(&mut shell)
        .and_then(|text| serde_json::from_str::<Vec<Task>>(&text).map_err(|e| e.to_string()));
    match tasks {
        Err(e) => scan.errors.push(format!("Task Scheduler: {e}")),
        Ok(tasks) => {
            let now = Timestamp::now();
            scan.jobs.extend(tasks.iter().map(|t| judge(t, now)));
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

    if !task.enabled {
        job.status = Status::Off;
        return job;
    }

    for action in &task.actions {
        let program = action.execute.trim().trim_matches('"');
        if files::is_missing(program) && files::is_missing(&format!("{program}.exe")) {
            job.find(Status::Broken, files::gone("program", program));
        }
        if let Some(script) = files::script_in(program, &files::windows_words(&action.arguments))
            && files::is_missing(&script)
        {
            job.find(Status::Broken, files::gone("script", &script));
        }
        let folder = action.folder.trim().trim_matches('"');
        if files::is_missing(folder) {
            job.find(Status::Broken, files::gone("folder it starts in", folder));
        }
    }

    if !task.read {
        job.find(Status::Unknown, "Windows would not show how it is set up");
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
        if !task.catchup && !task.running {
            job.reasons
                .push("it is not set to catch up on runs missed while the PC was off".into());
        }
    }
    job
}

/// What a "last run result" means, or `None` when it is not a failure.
pub fn failure(code: u32) -> Option<String> {
    let words = match code {
        // Success, the scheduler's own notes about a task (ready, running, not run yet, no
        // more runs and so on), queued, and "the last run is still going".
        0
        | 0x41300..=0x41305
        | 0x41307
        | 0x41308
        | 0x4131B
        | 0x4131C
        | 0x41325
        | 0x8004_131F
        | 0x8007_0420 => return None,
        1 => "the last run ended with an error (exit code 1)",
        2 | 0x8007_0002 => "the last run could not find a file it needs (code 2)",
        3 | 0x8007_0003 => "the last run could not find a folder it needs (code 3)",
        5 | 0x8007_0005 => "the last run was refused access (code 5)",
        0x41306 => "the last run was stopped before it finished",
        // what Windows PowerShell returns when it cannot use the file after -File
        0xFFFD_0000 => "PowerShell could not use the script it was given (gone, or misspelt)",
        0x8007_00C1 => "what it runs is not a Windows program",
        0x8007_02E4 => "its program needs administrator rights and the task does not have them",
        0x8007_0532 => "the password of its account has expired",
        0x8007_0533 => "its account is disabled",
        0x8007_0569 => "its account is not allowed to run tasks (log on as a batch job)",
        0x8007_0775 => "its account is locked out",
        0x8007_010B => "the folder it is set to start in is not valid",
        0x8007_042B => "the last run's program ended unexpectedly",
        0x8007_04DD => "it did not run because the user was not signed in",
        0x8007_052E => "the stored password no longer works",
        0x8007_10E0 => "Windows refused to start it (check its conditions and account)",
        0xC000_0005 => "the last run crashed (access violation)",
        0xC000_013A => "the last run was closed or interrupted",
        0xC000_0142 => "the last run's program could not start",
        n if n < 0x1_0000 => return Some(format!("the last run ended with exit code {n}")),
        n if n >= 0xFFFF_0000 => {
            let n = n.cast_signed();
            return Some(format!("the last run ended with exit code {n}"));
        }
        n => return Some(format!("the last run failed with error 0x{n:08X}")),
    };
    Some(words.to_string())
}

/// Room for a clock change and for a slow start.
const GRACE: SignedDuration = SignedDuration::from_hours(1);

/// Says why a task with a timetable should have run by now.
fn lateness(task: &Task, now: Timestamp) -> Option<String> {
    if !task.running
        && let Some(next) = task.next
        && now.duration_since(next) > GRACE
    {
        return Some(format!("it was due {} and has not run", ago(next, now)));
    }
    let live: Vec<&Trigger> = task
        .triggers
        .iter()
        .filter(|t| t.enabled && time(&t.end).is_none_or(|end| end > now))
        .collect();
    // The tightest timetable decides: the one that asks for the latest run.
    let (turn, trigger) = live
        .iter()
        .filter_map(|t| Some((turn(t, now)?, t)))
        .max_by_key(|(turn, _)| (!matches!(turn.every, Every::Once), turn.missed))?;
    let missed = match turn.every {
        Every::Once => turn.missed,
        _ => turn.missed.checked_sub(GRACE).ok()?,
    };
    let start = time(&trigger.start)?;
    let Some(last) = task.last else {
        if start > missed || task.changed.is_some_and(|c| c > missed) {
            return None;
        }
        return Some(match turn.every {
            Every::Once => format!(
                "it was to run once, {}, and never did",
                ago(turn.missed, now)
            ),
            Every::Period(every) => {
                format!("it should run {} but has never run", interval(every))
            }
            Every::Calendar => format!(
                "it was due {} and once more since, but has never run",
                ago(turn.missed, now)
            ),
        });
    };
    if last >= missed
        || start > missed
        || task.changed.is_some_and(|c| c > missed)
        || matches!(turn.every, Every::Once)
    {
        return None;
    }
    let due = match turn.every {
        Every::Period(every) => format!("it should run {}", interval(every)),
        _ => format!("it was due {} and once more since", ago(turn.missed, now)),
    };
    Some(if task.running {
        format!(
            "{due} but has been running for {}",
            span(now.duration_since(last))
        )
    } else {
        format!("{due} but last ran {}", ago(last, now))
    })
}

enum Every {
    Period(SignedDuration),
    /// Days of the week or month.
    Calendar,
    Once,
}

/// The time by which a task must have run, or it has missed two turns.
struct Turn {
    missed: Timestamp,
    every: Every,
}

/// None for what has no timetable: logon, startup, idle and event triggers.
fn turn(trigger: &Trigger, now: Timestamp) -> Option<Turn> {
    let day = SignedDuration::from_hours(24);
    let count = |text: &str| text.parse::<i64>().unwrap_or(1).clamp(1, 1000);
    // A repetition that stops after a while says nothing about the gaps between.
    let endless = trigger.during.is_empty() || duration(&trigger.during).is_some_and(|d| d >= day);
    let repeat = duration(&trigger.every).filter(|_| endless);
    let period = match trigger.kind.as_str() {
        "TimeTrigger" if repeat.is_none() => {
            let missed = time(&trigger.start)?;
            return (now.duration_since(missed) > GRACE).then_some(Turn {
                missed,
                every: Every::Once,
            });
        }
        "TimeTrigger" => repeat?,
        "ScheduleByDay" => {
            let days = SignedDuration::from_hours(24 * count(&trigger.days));
            repeat.unwrap_or(days).min(days)
        }
        // Windows counts these weeks in a way of its own, so only their length is used.
        "ScheduleByWeek" if count(&trigger.weeks) > 1 => {
            SignedDuration::from_hours(24 * 7 * count(&trigger.weeks))
        }
        "ScheduleByWeek" | "ScheduleByMonth" | "ScheduleByMonthDayOfWeek" => {
            return Some(Turn {
                missed: last_but_one(trigger, now)?,
                every: Every::Calendar,
            });
        }
        _ => return None,
    };
    Some(Turn {
        missed: now.checked_sub(period.checked_mul(2)?).ok()?,
        every: Every::Period(period),
    })
}

/// The last time but one that a weekly or monthly trigger was due.
fn last_but_one(trigger: &Trigger, now: Timestamp) -> Option<Timestamp> {
    // A start with an offset keeps to that offset, one without to the clock on the wall.
    let pieces = Pieces::parse(&trigger.start).ok()?;
    let zone = match pieces.to_numeric_offset() {
        Some(offset) => TimeZone::fixed(offset),
        None if trigger.start.ends_with('Z') => TimeZone::UTC,
        None => TimeZone::system(),
    };
    let clock = pieces.time()?;
    let mut date = now.to_zoned_datetime(zone.clone()).date();
    let mut turns = 0;
    // long enough for two turns of a yearly one
    for _ in 0..800 {
        if falls_on(trigger, date) {
            let at = zone.to_timestamp(date.to_datetime(clock)).ok()?;
            if at < now {
                turns += 1;
                if turns == 2 {
                    return Some(at);
                }
            }
        }
        date = date.checked_sub(1.day()).ok()?;
    }
    None
}

fn falls_on(trigger: &Trigger, date: Date) -> bool {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let weekday = match date.weekday() {
        Weekday::Monday => "Monday",
        Weekday::Tuesday => "Tuesday",
        Weekday::Wednesday => "Wednesday",
        Weekday::Thursday => "Thursday",
        Weekday::Friday => "Friday",
        Weekday::Saturday => "Saturday",
        Weekday::Sunday => "Sunday",
    };
    let has = |list: &[String], what: &str| list.iter().any(|w| w.eq_ignore_ascii_case(what));
    let month = || has(&trigger.months, MONTHS[date.month() as usize - 1]);
    let (day, days) = (date.day(), date.days_in_month());
    match trigger.kind.as_str() {
        "ScheduleByWeek" => has(&trigger.weekdays, weekday),
        "ScheduleByMonth" => {
            month()
                && (has(&trigger.month_days, &day.to_string())
                    || (day == days && has(&trigger.month_days, "Last")))
        }
        "ScheduleByMonthDayOfWeek" => {
            month()
                && has(&trigger.weekdays, weekday)
                && (has(&trigger.month_weeks, &((day - 1) / 7 + 1).to_string())
                    || (day + 7 > days && has(&trigger.month_weeks, "Last")))
        }
        _ => false,
    }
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
