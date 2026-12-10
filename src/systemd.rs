//! systemd timers, and services that have failed.

use crate::{Job, Scan, Status, ago, files};
use jiff::Timestamp;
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

/// `--timestamp=unix` writes `@1700000000`.
fn time(text: &str) -> Option<Timestamp> {
    let seconds: i64 = text.strip_prefix('@')?.parse().ok()?;
    Timestamp::from_second(seconds).ok().filter(|_| seconds > 0)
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

pub fn judge_timer(timer: &Unit, service: Option<&Unit>, now: Timestamp) -> Job {
    let mut job = Job::new(get(timer, "Id"), "systemd");
    job.last_run = time(get(timer, "LastTriggerUSec"));
    job.next_run = time(get(timer, "NextElapseUSecRealtime"));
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
        Some(service) => judge_service(&mut job, service),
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
ExecMainStatus,ExecStart,LastTriggerUSec,NextElapseUSecRealtime,ConditionResult,ConditionTimestamp";

fn systemctl(user: bool, args: &[&str]) -> Result<String, String> {
    let mut command = Command::new("systemctl");
    command.arg("--no-pager");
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
    let timers = show(user, &names(user, &["--type=timer"])?)?;
    let wanted: Vec<String> = timers.iter().map(|t| get(t, "Unit").to_string()).collect();
    let services = show(user, &wanted)?;
    let now = Timestamp::now();
    let mut jobs: Vec<Job> = timers
        .iter()
        .map(|t| {
            let service = services.iter().find(|s| get(s, "Id") == get(t, "Unit"));
            judge_timer(t, service, now)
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
