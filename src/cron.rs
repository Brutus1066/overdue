//! cron. It keeps no record of how a job went, so only what can be seen
//! without one is reported: a missing program, or no cron service to run it.

use crate::{Job, Scan, Status, files};
use std::path::Path;
use std::process::Command;

/// Reads a crontab. `has_user` is true for system files, which name the account
/// between the schedule and the command.
pub fn jobs(text: &str, origin: &str, has_user: bool) -> Vec<Job> {
    let mut jobs = Vec::new();
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let first = line.split_whitespace().next().unwrap_or_default();
        // `PATH=/bin` and `MAILTO = ""` set the environment.
        if first.contains('=') || line[first.len()..].trim_start().starts_with('=') {
            continue;
        }
        let skip = if first.starts_with('@') { 1 } else { 5 } + usize::from(has_user);
        let mut rest = line;
        for _ in 0..skip {
            rest = rest
                .trim_start_matches(|c: char| !c.is_whitespace())
                .trim_start();
        }
        if rest.is_empty() {
            continue;
        }
        let mut job = Job::new(format!("{origin}:{}", number + 1), "cron");
        job.command = rest.to_string();
        check(&mut job, rest);
        if job.status == Status::Ok {
            job.find(Status::Unknown, "cron keeps no record of how it went");
        }
        jobs.push(job);
    }
    jobs
}

fn check(job: &mut Job, command: &str) {
    let words = files::words(command);
    // Leading `NAME=value` words are not the program.
    let mut words = words.into_iter().skip_while(|w| w.contains('='));
    let Some(program) = words.next() else {
        return;
    };
    // `~`, `$VAR` and wildcards cannot be resolved here, so they are not judged.
    let plain = |path: &str| !path.contains(['$', '~', '*', '?', '`']);
    if plain(&program) && files::is_missing(&program) {
        job.find(Status::Broken, format!("the program is gone: {program}"));
    }
    let arguments: Vec<String> = words.collect();
    if let Some(script) = files::script_in(&program, &arguments)
        && plain(script)
        && files::is_missing(script)
    {
        job.find(Status::Broken, format!("the script is gone: {script}"));
    }
}

fn daemon_running() -> Option<bool> {
    // systemd-cron turns crontabs into systemd timers, so there is no daemon to find.
    let generator = "systemd/system-generators/systemd-crontab-generator";
    if ["/usr/lib", "/lib"]
        .iter()
        .any(|d| Path::new(d).join(generator).exists())
    {
        return Some(true);
    }
    // Some servers hide other users' processes. Then cron cannot be looked for.
    std::fs::read_to_string("/proc/1/comm").ok()?;
    let processes = std::fs::read_dir("/proc").ok()?;
    Some(processes.flatten().any(|p| {
        std::fs::read_to_string(p.path().join("comm"))
            .is_ok_and(|name| matches!(name.trim(), "cron" | "crond" | "fcron"))
    }))
}

pub fn collect(scan: &mut Scan) {
    let mut found = Vec::new();
    let mut crontab = Command::new("crontab");
    // `crontab -l` fails when you simply have no crontab, which is not an error.
    match crate::output(crontab.arg("-l").env("LC_ALL", "C")) {
        Ok(text) => found.extend(jobs(&text, "your crontab", false)),
        Err(e) if e.contains("no crontab") || e.starts_with("could not run") => {}
        Err(e) => scan.errors.push(format!("your crontab: {e}")),
    }
    let mut system = vec![Path::new("/etc/crontab").to_path_buf()];
    match std::fs::read_dir("/etc/cron.d") {
        Ok(dir) => system.extend(dir.flatten().map(|f| f.path())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => scan.errors.push(format!("/etc/cron.d: {e}")),
    }
    for file in system {
        // cron itself skips names with a dot, such as `job.dpkg-old`.
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        if name.contains('.') {
            continue;
        }
        match std::fs::read_to_string(&file) {
            Ok(text) => found.extend(jobs(&text, &file.to_string_lossy(), true)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => scan.errors.push(format!("{}: {e}", file.display())),
        }
    }
    if daemon_running() == Some(false) {
        for job in &mut found {
            job.find(
                Status::Broken,
                "no cron service is running, so nothing will start it",
            );
        }
    }
    scan.jobs.append(&mut found);
}
