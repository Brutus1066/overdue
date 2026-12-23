//! systemd timers, and services that have failed.

use crate::{Job, Scan, Status, ago, files, span};
use jiff::civil::DateTime;
use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

pub type Unit = HashMap<String, String>;

/// Reads `systemctl show` output: blocks of `Key=value`, one block for each unit.
pub fn units(text: &str) -> Vec<Unit> {
    text.split("\n\n")
        .map(|block| {
            let mut unit = Unit::new();
            for (key, value) in block.lines().filter_map(|l| l.split_once('=')) {
                // A service may list several commands, one on each line.
                let old = unit.entry(key.to_string()).or_default();
                if !old.is_empty() {
                    old.push('\n');
                }
                old.push_str(value);
            }
            unit
        })
        .filter(|unit| unit.contains_key("Id"))
        .collect()
}

fn get<'a>(unit: &'a Unit, key: &str) -> &'a str {
    unit.get(key).map_or("", String::as_str)
}

/// `--timestamp=unix` writes `@1700000000`, but not for the times of a timer: those are
/// `Sun 2026-12-20 00:33:47 UTC`, in the zone systemctl was told to use.
fn time(text: &str) -> Option<Timestamp> {
    if let Some(seconds) = text.strip_prefix('@') {
        let seconds: i64 = seconds.parse().ok()?;
        return Timestamp::from_second(seconds).ok().filter(|_| seconds > 0);
    }
    let (_, rest) = text.split_once(' ')?;
    let rest = rest.strip_suffix(" UTC")?;
    let local: DateTime = rest.parse().ok()?;
    TimeZone::UTC.to_timestamp(local).ok()
}

/// `3d 15min 12.963663s`, as systemd writes a time since the machine started.
fn since_boot(text: &str) -> Option<SignedDuration> {
    let mut sum = 0.0;
    for part in text.split_whitespace() {
        let split = part.find(|c: char| c.is_ascii_alphabetic())?;
        let (n, unit) = part.split_at(split);
        let seconds = match unit {
            "y" => 31_557_600.0,
            "month" => 2_629_800.0,
            "w" => 604_800.0,
            "d" => 86_400.0,
            "h" => 3_600.0,
            "min" => 60.0,
            "s" => 1.0,
            "ms" => 0.001,
            "us" => 0.000_001,
            _ => return None,
        };
        sum += n.parse::<f64>().ok()? * seconds;
    }
    (sum > 0.0).then(|| SignedDuration::from_secs(sum as i64))
}

/// When the machine started.
fn boot(now: Timestamp) -> Option<Timestamp> {
    let text = std::fs::read_to_string("/proc/uptime").ok()?;
    let up: f64 = text.split_whitespace().next()?.parse().ok()?;
    now.checked_sub(SignedDuration::from_secs(up as i64)).ok()
}

/// The program and command line out of
/// `{ path=/usr/bin/x ; argv[]=/usr/bin/x -a ; ignore_errors=no ; ... }`.
fn command(exec: &str) -> (&str, &str) {
    let field = |name: &str| {
        exec.split_once(name)
            .and_then(|(_, rest)| rest.split_once(" ;"))
            .map_or("", |(value, _)| value)
    };
    (field("path="), field("argv[]="))
}

/// What the numbers mean that systemd gives when it could not even start the program.
fn not_started(status: &str) -> Option<&'static str> {
    Some(match status {
        "200" => "the folder it starts in is not there",
        "203" => "its program could not be started",
        "216" => "its group does not exist",
        "217" => "its user does not exist",
        _ => return None,
    })
}

/// Judges a service on its own, or the one a timer starts.
fn judge_service(job: &mut Job, service: &Unit) {
    let name = get(service, "Id");
    match get(service, "LoadState") {
        "not-found" => {
            job.find(Status::Broken, format!("{name} does not exist"));
            return;
        }
        "masked" => {
            job.find(
                Status::Broken,
                format!("{name} is masked, so nothing can start it (systemctl unmask {name})"),
            );
            return;
        }
        "bad-setting" | "error" => {
            job.find(
                Status::Broken,
                format!("systemd cannot read {name} (systemd-analyze verify {name})"),
            );
            return;
        }
        _ => {}
    }
    let execs: Vec<&str> = get(service, "ExecStart").lines().collect();
    let lines: Vec<&str> = execs.iter().map(|e| command(e).1).collect();
    job.command = lines.join(" && ");
    // With a root of its own, its paths are not the ones seen here.
    job.account = Some(get(service, "User").to_string()).filter(|u| !u.is_empty());
    let own_root = ["RootDirectory", "RootImage"]
        .iter()
        .any(|k| !matches!(get(service, k), "" | "/"));
    for exec in execs.iter().filter(|_| !own_root) {
        // `ExecStart=-/x`: whoever wrote it does not mind when it fails
        if exec.contains(" ignore_errors=yes ") {
            continue;
        }
        let (program, line) = command(exec);
        if files::is_missing(program) {
            job.find(Status::Broken, files::gone("program", program));
            continue;
        }
        if let Some(why) = files::cannot_start(program, None) {
            job.find(Status::Broken, why);
        }
        // systemd prints the words without the quotes that kept them together
        let arguments: Vec<String> = line
            .split_whitespace()
            .skip(1)
            .map(str::to_string)
            .collect();
        if let Some(script) = files::script_in(program, &arguments)
            && files::is_missing(&script)
        {
            job.find(Status::Broken, files::gone("script", &script));
        }
    }
    let result = get(service, "Result");
    if get(service, "ActiveState") == "failed" || !matches!(result, "" | "success") {
        let status = get(service, "ExecMainStatus");
        let why = match result {
            "exit-code" => match not_started(status) {
                Some(why) => format!("{why} (exit code {status})"),
                None => format!("exit code {status}"),
            },
            "signal" => "it was killed by a signal".into(),
            "core-dump" => "it crashed".into(),
            "timeout" => "it took too long and was stopped".into(),
            "oom-kill" => "it ran out of memory".into(),
            "start-limit-hit" => "it failed too often and systemd stopped retrying".into(),
            other => other.to_string(),
        };
        job.find(Status::Failing, format!("the last run failed: {why}"));
    } else if job.status == Status::Ok && skipped(service) {
        job.status = Status::Off;
        job.reasons.push(format!(
            "each time, systemd skips {name} because its conditions are not met"
        ));
    }
}

/// systemd skips a unit on purpose when its conditions are not met, for example one that only
/// makes sense outside a virtual machine.
fn skipped(unit: &Unit) -> bool {
    get(unit, "ConditionResult") == "no" && !get(unit, "ConditionTimestamp").is_empty()
}

/// A job that started and never came back, such as a copy to a share that went away.
/// systemd does not start it again while it hangs.
const HANGING: SignedDuration = SignedDuration::from_hours(24);

pub fn judge_timer(
    timer: &Unit,
    service: Option<&Unit>,
    boot: Option<Timestamp>,
    now: Timestamp,
) -> Job {
    let mut job = Job::new(get(timer, "Id"), "systemd");
    job.last_run = time(get(timer, "LastTriggerUSec"));
    job.next_run = time(get(timer, "NextElapseUSecRealtime")).or_else(|| {
        // a timer that counts from the start of the machine or from its last run
        let after = since_boot(get(timer, "NextElapseUSecMonotonic"))?;
        boot?.checked_add(after).ok()
    });
    if get(timer, "ActiveState") != "active" {
        if skipped(timer) {
            job.status = Status::Off;
            job.reasons
                .push("its conditions are not met on this machine".into());
            return job;
        }
        if get(timer, "ActiveState") == "failed" {
            job.find(
                Status::Broken,
                "the timer itself has failed, so it no longer fires (journalctl -u shows why)",
            );
        } else if get(timer, "UnitFileState").starts_with("enabled") {
            job.find(
                Status::Broken,
                "it is enabled but not running, so it will not fire",
            );
        } else {
            job.status = Status::Off;
            return job;
        }
    } else if let Some(next) = job.next_run
        && now.duration_since(next).as_secs() > 3600
    {
        let due = ago(next, now);
        job.find(Status::Late, format!("it was due {due} and has not fired"));
    } else if get(timer, "SubState") == "elapsed" && job.last_run.is_none() {
        // Running, but with no next time and no run since the machine started.
        if get(timer, "TimersCalendar").is_empty() {
            job.find(
                Status::Broken,
                "it has never fired and never will: it only counts from its own last run (add OnActiveSec= or OnBootSec=)",
            );
        } else {
            job.status = Status::Off;
            job.reasons.push("its date is past".into());
            return job;
        }
    }
    match service {
        Some(service) => {
            judge_service(&mut job, service);
            let started = time(get(service, "InactiveExitTimestamp"));
            if get(service, "Type") == "oneshot"
                && get(service, "ActiveState") == "activating"
                && let Some(busy) = started.map(|s| now.duration_since(s))
                && busy > HANGING
            {
                job.find(
                    Status::Late,
                    format!(
                        "it has been running for {} and blocks the next run",
                        span(busy)
                    ),
                );
            }
        }
        None => job.find(Status::Unknown, "could not read the service it starts"),
    }
    job
}

pub fn judge_failed(service: &Unit) -> Job {
    let mut job = Job::new(get(service, "Id"), "systemd");
    judge_service(&mut job, service);
    job
}

const PROPERTIES: &str = "--property=Id,Unit,LoadState,ActiveState,SubState,UnitFileState,Result,\
ExecMainStatus,ExecStart,LastTriggerUSec,NextElapseUSecRealtime,NextElapseUSecMonotonic,\
TimersCalendar,ConditionResult,ConditionTimestamp,Type,InactiveExitTimestamp,\
RootDirectory,RootImage,User";

/// The systemd that runs the machine, or the one of a user who is signed in.
struct Scope {
    /// Added to the names of its jobs.
    label: String,
    session: Option<Session>,
}

struct Session {
    dir: PathBuf,
    uid: u32,
    gid: u32,
    /// Whether it is somebody else's. Only root may ask that one.
    other: bool,
}

#[cfg(unix)]
fn become_user(command: &mut Command, session: &Session) {
    use std::os::unix::process::CommandExt;
    if session.other {
        command.uid(session.uid).gid(session.gid).current_dir("/");
    }
}

#[cfg(not(unix))]
fn become_user(_: &mut Command, session: &Session) {
    let _ = (session.uid, session.gid, session.other);
}

/// The sessions this account may ask: its own, and as root everybody's.
#[cfg(unix)]
fn sessions() -> Vec<Scope> {
    use std::os::unix::fs::MetadataExt;
    let me = rustix::process::geteuid().as_raw();
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/run/user").into_iter().flatten() {
        let Some(dir) = entry.ok().map(|e| e.path()) else {
            continue;
        };
        let Ok(meta) = std::fs::metadata(&dir) else {
            continue;
        };
        let other = meta.uid() != me;
        // Without it there is no systemd for this user. The D-Bus socket next to it may be
        // missing where systemd is there.
        let there = matches!(dir.join("systemd/private").try_exists(), Ok(true));
        if (other && me != 0) || !there {
            continue;
        }
        let label = if other {
            format!(" (user {})", account(meta.uid()))
        } else {
            " (user)".into()
        };
        found.push(Scope {
            label,
            session: Some(Session {
                dir,
                uid: meta.uid(),
                gid: meta.gid(),
                other,
            }),
        });
    }
    found
}

#[cfg(not(unix))]
fn sessions() -> Vec<Scope> {
    Vec::new()
}

#[cfg(unix)]
fn account(uid: u32) -> String {
    let uid = uid.to_string();
    crate::output(Command::new("getent").args(["passwd", &uid]))
        .ok()
        .and_then(|line| line.split(':').next().map(str::to_string))
        .filter(|name| !name.is_empty())
        .unwrap_or(uid)
}

impl Scope {
    fn systemctl(&self, args: &[&str]) -> Result<String, String> {
        let mut command = Command::new("systemctl");
        command
            .arg("--no-pager")
            .env("TZ", "UTC")
            .env("LC_ALL", "C");
        if let Some(session) = &self.session {
            command
                .arg("--user")
                .env("XDG_RUNTIME_DIR", &session.dir)
                .env_remove("DBUS_SESSION_BUS_ADDRESS");
            become_user(&mut command, session);
        }
        crate::output(command.args(args))
    }

    fn show(&self, names: &[String]) -> Result<Vec<Unit>, String> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let mut args = vec!["show", "--timestamp=unix", PROPERTIES, "--"];
        args.extend(names.iter().map(String::as_str));
        self.systemctl(&args).map(|text| units(&text))
    }

    fn names(&self, filter: &[&str]) -> Result<Vec<String>, String> {
        let mut args = vec!["list-units", "--all", "--plain", "--no-legend", "--full"];
        args.extend_from_slice(filter);
        let text = self.systemctl(&args)?;
        Ok(text
            .lines()
            .filter_map(|l| l.split_whitespace().next())
            .map(str::to_string)
            .collect())
    }

    fn read(&self) -> Result<Vec<Job>, String> {
        let mut timers = self.show(&self.names(&["--type=timer"])?)?;
        // Another unit only mentions it; it was never installed, so it is nobody's job.
        timers.retain(|t| get(t, "LoadState") != "not-found");
        // systemctl refuses the whole question when one name in it is empty.
        let mut wanted: Vec<String> = timers.iter().map(|t| get(t, "Unit").to_string()).collect();
        wanted.retain(|n| !n.is_empty());
        let services = self.show(&wanted)?;
        let now = Timestamp::now();
        let boot = boot(now);
        let mut jobs: Vec<Job> = timers
            .iter()
            .map(|t| {
                let service = services.iter().find(|s| get(s, "Id") == get(t, "Unit"));
                judge_timer(t, service, boot, now)
            })
            .collect();
        let mut failed = self.names(&["--type=service", "--state=failed"])?;
        failed.retain(|n| !wanted.contains(n));
        jobs.extend(self.show(&failed)?.iter().map(judge_failed));
        for job in &mut jobs {
            job.name.push_str(&self.label);
            job.account = match &self.session {
                // the system's own jobs run as root unless they say otherwise
                None => job.account.take().or(Some("root".into())),
                Some(session) => Some(session.uid.to_string()),
            };
        }
        Ok(jobs)
    }
}

pub fn collect(scan: &mut Scan) {
    // The check systemd itself uses to tell whether it is running the machine.
    if !Path::new("/run/systemd/system").is_dir() {
        return;
    }
    let mut scopes = vec![Scope {
        label: String::new(),
        session: None,
    }];
    scopes.extend(sessions());
    for scope in scopes {
        match scope.read() {
            Ok(mut jobs) => scan.jobs.append(&mut jobs),
            Err(e) => scan.errors.push(format!("systemd{}: {e}", scope.label)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_as_systemd_257_writes_them() {
        let t = time("Sun 2026-12-20 00:33:47 UTC").unwrap();
        assert_eq!(t, "2026-12-20T00:33:47Z".parse().unwrap());
        assert_eq!(time("@1797553120").unwrap().as_second(), 1_797_553_120);
        for nothing in ["", "@0", "n/a", "Sun 2026-12-20 00:33:47 CET"] {
            assert_eq!(time(nothing), None, "{nothing}");
        }
        let d = since_boot("3d 15min 12.963663s").unwrap();
        assert_eq!(d.as_secs(), 3 * 86_400 + 15 * 60 + 12);
        assert_eq!(since_boot("infinity"), None);
        assert_eq!(since_boot("0"), None);
    }

    #[test]
    fn a_job_that_hangs_is_late() {
        let now: Timestamp = "2026-12-20T12:00:00Z".parse().unwrap();
        let unit = |t: &str| units(t).remove(0);
        let timer = unit(
            "Id=a.timer\nUnit=a.service\nActiveState=active\nNextElapseUSecRealtime=\nNextElapseUSecMonotonic=1h\n",
        );
        let since = |t: &str| {
            let s = unit(&format!(
                "Id=a.service\nType=oneshot\nActiveState=activating\nResult=success\nInactiveExitTimestamp={t}\n"
            ));
            let boot = "2026-12-20T11:30:00Z".parse().ok();
            judge_timer(&timer, Some(&s), boot, now)
        };
        let hanging = since("Thu 2026-12-17 11:00:00 UTC");
        assert_eq!(hanging.status, Status::Late);
        assert!(
            hanging.reasons[0].contains("3 days"),
            "{:?}",
            hanging.reasons
        );
        let busy = since("Sun 2026-12-20 11:00:00 UTC");
        assert_eq!(busy.status, Status::Ok);
        assert_eq!(busy.next_run, "2026-12-20T12:30:00Z".parse().ok());
    }

    /// The units below are what systemd 257 printed for real ones.
    fn judged(timer: &str, service: &str) -> Job {
        let unit = |t: &str| units(t).remove(0);
        judge_timer(
            &unit(&format!("Id=a.timer\nUnit=a.service\n{timer}\n")),
            Some(&unit(&format!("Id=a.service\n{service}\n"))),
            None,
            "2026-12-23T21:21:00Z".parse().unwrap(),
        )
    }

    #[test]
    fn timers_that_run_but_never_start_anything() {
        let waiting = "LoadState=loaded\nActiveState=active\nSubState=waiting";
        let elapsed = "LoadState=loaded\nActiveState=active\nSubState=elapsed\nNextElapseUSecMonotonic=infinity\nLastTriggerUSec=";
        let fine = "LoadState=loaded\nActiveState=inactive\nResult=success";
        let status = |t: &str, s: &str| judged(t, s).status;
        assert_eq!(status(waiting, fine), Status::Ok);
        assert_eq!(status(elapsed, fine), Status::Broken);
        let past = format!(
            "{elapsed}\nTimersCalendar={{ OnCalendar=2020-01-01 00:00:00 ; next_elapse=(null) }}"
        );
        assert_eq!(status(&past, fine), Status::Off);
        // it did its one run after the start of the machine
        let ran = elapsed.replace("Trigger", "TriggerX")
            + "\nLastTriggerUSec=Wed 2026-12-23 20:00:00 UTC";
        assert_eq!(status(&ran, fine), Status::Ok);
        for state in ["masked", "bad-setting", "not-found"] {
            let service = format!("LoadState={state}\nActiveState=inactive\nResult=success");
            assert_eq!(status(waiting, &service), Status::Broken, "{state}");
        }
        // a timer whose service was masked while it ran; nobody had enabled it
        let failed = "ActiveState=failed\nSubState=failed\nResult=resources\nUnitFileState=static";
        assert_eq!(status(failed, fine), Status::Broken);
        let unmet = format!("{fine}\nConditionResult=no\nConditionTimestamp=@1798060819");
        assert_eq!(status(waiting, &unmet), Status::Off);
        // before its first run the conditions have not been looked at
        let new = format!("{fine}\nConditionResult=no\nConditionTimestamp=");
        assert_eq!(status(waiting, &new), Status::Ok);
    }

    #[test]
    fn every_command_of_a_service_is_looked_at() {
        let gone = std::env::temp_dir().join("overdue-no-such-program");
        let gone = gone.display();
        let exec = |errors: &str| {
            format!(
                "LoadState=loaded\nResult=success\nExecStart={{ path=relative ; argv[]=relative -a ; ignore_errors=no ; }}\nExecStart={{ path={gone} ; argv[]={gone} b ; ignore_errors={errors} ; }}"
            )
        };
        let job = judged("ActiveState=active", &exec("no"));
        assert_eq!(job.status, Status::Broken);
        assert_eq!(job.command, format!("relative -a && {gone} b"));
        assert_eq!(
            judged("ActiveState=active", &exec("yes")).status,
            Status::Ok
        );
        let rooted = exec("no") + "\nRootDirectory=/srv/x";
        assert_eq!(judged("ActiveState=active", &rooted).status, Status::Ok);
    }

    #[test]
    fn why_systemd_could_not_start_it() {
        let job = judged("ActiveState=active", "Result=exit-code\nExecMainStatus=217");
        assert_eq!(
            job.reasons,
            ["the last run failed: its user does not exist (exit code 217)"]
        );
    }
}
