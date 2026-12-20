//! systemd timers, and services that have failed.

use crate::{Job, Scan, Status, ago, files, span};
use jiff::civil::DateTime;
use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

pub type Unit = HashMap<String, String>;

/// Reads `systemctl show` output: blocks of `Key=value`, one block for each unit.
pub fn units(text: &str) -> Vec<Unit> {
    text.split("\n\n")
        .map(|block| {
            let mut unit = Unit::new();
            for (key, value) in block.lines().filter_map(|l| l.split_once('=')) {
                // A service may list several commands. The first one is the one to check.
                unit.entry(key.to_string()).or_insert(value.to_string());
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
/// `ExecStart={ path=/usr/bin/x ; argv[]=/usr/bin/x -a ; ... }`.
fn command(service: &Unit) -> (&str, &str) {
    let exec = get(service, "ExecStart");
    let field = |name: &str| {
        exec.split_once(name)
            .and_then(|(_, rest)| rest.split_once(" ;"))
            .map_or("", |(value, _)| value)
    };
    (field("path="), field("argv[]="))
}

/// Judges a service on its own, or the one a timer starts.
fn judge_service(job: &mut Job, service: &Unit) {
    let (program, line) = command(service);
    job.command = line.to_string();
    if get(service, "LoadState") == "not-found" {
        let name = get(service, "Id");
        job.find(Status::Broken, format!("{name} does not exist"));
        return;
    }
    if files::is_missing(program) {
        job.find(Status::Broken, format!("the program is gone: {program}"));
    }
    let arguments: Vec<String> = files::words(line).into_iter().skip(1).collect();
    if let Some(script) = files::script_in(program, &arguments)
        && files::is_missing(script)
    {
        job.find(Status::Broken, format!("the script is gone: {script}"));
    }
    let result = get(service, "Result");
    if get(service, "ActiveState") == "failed" || !matches!(result, "" | "success") {
        let why = match result {
            "exit-code" => format!("exit code {}", get(service, "ExecMainStatus")),
            "signal" => "it was killed by a signal".into(),
            "core-dump" => "it crashed".into(),
            "timeout" => "it took too long and was stopped".into(),
            "oom-kill" => "it ran out of memory".into(),
            "start-limit-hit" => "it failed too often and systemd stopped retrying".into(),
            other => other.to_string(),
        };
        job.find(Status::Failing, format!("the last run failed: {why}"));
    }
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
    // systemd skips a unit on purpose when its conditions are not met, for
    // example one that only makes sense outside a virtual machine.
    let skipped =
        get(timer, "ConditionResult") == "no" && !get(timer, "ConditionTimestamp").is_empty();
    if get(timer, "ActiveState") != "active" {
        if skipped {
            job.status = Status::Off;
            job.reasons
                .push("its conditions are not met on this machine".into());
            return job;
        }
        if get(timer, "UnitFileState").starts_with("enabled") {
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

const PROPERTIES: &str = "--property=Id,Unit,LoadState,ActiveState,UnitFileState,Result,\
ExecMainStatus,ExecStart,LastTriggerUSec,NextElapseUSecRealtime,NextElapseUSecMonotonic,\
ConditionResult,ConditionTimestamp,Type,InactiveExitTimestamp";

fn systemctl(user: bool, args: &[&str]) -> Result<String, String> {
    let mut command = Command::new("systemctl");
    command
        .arg("--no-pager")
        .env("TZ", "UTC")
        .env("LC_ALL", "C");
    if user {
        command.arg("--user");
    }
    crate::output(command.args(args))
}

fn show(user: bool, names: &[String]) -> Result<Vec<Unit>, String> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let mut args = vec!["show", "--timestamp=unix", PROPERTIES, "--"];
    args.extend(names.iter().map(String::as_str));
    systemctl(user, &args).map(|text| units(&text))
}

fn names(user: bool, filter: &[&str]) -> Result<Vec<String>, String> {
    let mut args = vec!["list-units", "--all", "--plain", "--no-legend", "--full"];
    args.extend_from_slice(filter);
    let text = systemctl(user, &args)?;
    Ok(text
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .map(str::to_string)
        .collect())
}

fn read(user: bool) -> Result<Vec<Job>, String> {
    let mut timers = show(user, &names(user, &["--type=timer"])?)?;
    // Another unit only mentions it; it was never installed, so it is nobody's job.
    timers.retain(|t| get(t, "LoadState") != "not-found");
    // systemctl refuses the whole question when one name in it is empty.
    let mut wanted: Vec<String> = timers.iter().map(|t| get(t, "Unit").to_string()).collect();
    wanted.retain(|n| !n.is_empty());
    let services = show(user, &wanted)?;
    let now = Timestamp::now();
    let boot = boot(now);
    let mut jobs: Vec<Job> = timers
        .iter()
        .map(|t| {
            let service = services.iter().find(|s| get(s, "Id") == get(t, "Unit"));
            judge_timer(t, service, boot, now)
        })
        .collect();
    let mut failed = names(user, &["--type=service", "--state=failed"])?;
    failed.retain(|n| !wanted.contains(n));
    jobs.extend(show(user, &failed)?.iter().map(judge_failed));
    Ok(jobs)
}

pub fn collect(scan: &mut Scan) {
    // The check systemd itself uses to tell whether it is running the machine.
    if !Path::new("/run/systemd/system").is_dir() {
        return;
    }
    // As root through sudo, or over ssh, there is often no user session to ask.
    let session =
        std::env::var_os("XDG_RUNTIME_DIR").is_some_and(|dir| Path::new(&dir).join("bus").exists());
    let scopes: &[(bool, &str)] = if session {
        &[(false, "systemd"), (true, "systemd (your user)")]
    } else {
        &[(false, "systemd")]
    };
    for &(user, who) in scopes {
        match read(user) {
            Ok(mut jobs) => {
                if user {
                    for job in &mut jobs {
                        job.name = format!("{} (user)", job.name);
                    }
                }
                scan.jobs.append(&mut jobs);
            }
            Err(e) => scan.errors.push(format!("{who}: {e}")),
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
}
