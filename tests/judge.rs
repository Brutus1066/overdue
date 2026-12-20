use jiff::{Timestamp, tz::TimeZone};
use overdue::cronlog::Log;
use overdue::windows::{Action, Task, Trigger};
use overdue::{Job, Status, cron, files, systemd, windows};

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

const NOW: &str = "2026-12-10T12:00:00Z";

/// A daily task that last ran at `last` and ended with `result`.
fn daily(last: Option<&str>, result: u32) -> Task {
    Task {
        name: "backup".into(),
        path: r"\".into(),
        state: "Ready".into(),
        read: true,
        last: last.map(at),
        result,
        triggers: vec![Trigger {
            kind: "MSFT_TaskDailyTrigger".into(),
            enabled: true,
            start: "2026-01-01T02:00:00Z".into(),
            days: 1,
            ..Trigger::default()
        }],
        ..Task::default()
    }
}

fn status(task: &Task) -> Status {
    windows::judge(task, at(NOW)).status
}

#[test]
fn a_task_that_ran_last_night_is_fine() {
    assert_eq!(status(&daily(Some("2026-12-10T02:00:00Z"), 0)), Status::Ok);
}

#[test]
fn an_error_code_is_a_failure_with_the_code_in_words() {
    let job = windows::judge(&daily(Some("2026-12-10T02:00:00Z"), 7), at(NOW));
    assert_eq!(job.status, Status::Failing);
    assert!(job.reasons[0].contains("exit code 7"));
}

#[test]
fn codes_that_only_describe_the_state_are_not_failures() {
    for code in [0, 0x41300, 0x41301, 0x41303, 0x41325, 0x8004_131F] {
        assert_eq!(windows::failure(code), None, "{code:#X}");
    }
}

#[test]
fn a_daily_task_that_stopped_weeks_ago_is_late() {
    assert_eq!(
        status(&daily(Some("2026-11-20T02:00:00Z"), 0)),
        Status::Late
    );
}

#[test]
fn one_skipped_day_is_no_alarm() {
    assert_eq!(status(&daily(Some("2026-12-09T02:00:00Z"), 0)), Status::Ok);
}

#[test]
fn a_daily_task_that_has_never_run_is_late() {
    assert_eq!(status(&daily(None, 0x41303)), Status::Late);
}

#[test]
fn a_task_made_today_is_not_late() {
    let mut task = daily(None, 0x41303);
    task.triggers[0].start = "2026-12-10T11:00:00Z".into();
    assert_eq!(status(&task), Status::Ok);
}

#[test]
fn an_ended_or_switched_off_trigger_is_never_late() {
    let mut task = daily(Some("2026-11-01T02:00:00Z"), 0);
    task.triggers[0].end = "2026-11-02T00:00:00Z".into();
    assert_eq!(status(&task), Status::Ok);
    task.triggers[0].end.clear();
    task.triggers[0].enabled = false;
    assert_eq!(status(&task), Status::Ok);
}

#[test]
fn a_logon_task_has_no_timetable_to_be_late_for() {
    let mut task = daily(Some("2026-01-02T02:00:00Z"), 0);
    task.triggers[0].kind = "MSFT_TaskLogonTrigger".into();
    assert_eq!(status(&task), Status::Ok);
}

#[test]
fn a_repetition_counts_only_when_it_never_stops() {
    let mut task = daily(Some("2026-12-10T02:00:00Z"), 0);
    task.triggers[0].every = "PT1H".into();
    assert_eq!(status(&task), Status::Late);
    task.triggers[0].during = "PT4H".into();
    assert_eq!(status(&task), Status::Ok);
}

#[test]
fn a_disabled_task_is_off_whatever_else_is_wrong() {
    let mut task = daily(Some("2026-01-02T02:00:00Z"), 1);
    task.state = "Disabled".into();
    assert_eq!(status(&task), Status::Off);
}

#[test]
fn a_missing_program_breaks_a_task_that_has_not_failed_yet() {
    let gone = std::env::temp_dir().join("overdue-no-such-program.exe");
    let mut task = daily(Some("2026-12-10T02:00:00Z"), 0);
    task.actions.push(Action {
        execute: format!("\"{}\"", gone.display()),
        arguments: String::new(),
    });
    assert_eq!(status(&task), Status::Broken);
}

#[test]
fn only_the_script_to_be_run_is_looked_for() {
    let words = |line| files::words(line);
    let args = words("-NoProfile -File /opt/job.ps1 -Out /opt/new.js");
    assert_eq!(
        files::script_in("powershell.exe", &args),
        Some("/opt/job.ps1")
    );
    assert_eq!(files::script_in("/usr/bin/backup", &args), None);
    // The first argument is a program option, so the later file is not a script.
    let args = words("/opt/input.txt /opt/output.js");
    assert_eq!(files::script_in("python3", &args), None);
}

#[test]
fn relative_and_network_paths_are_never_called_missing() {
    assert!(!files::is_missing("backup.exe"));
    assert!(!files::is_missing(r"\\server\share\backup.exe"));
}

fn crontab(text: &str, strict: bool, user: Option<&str>, log: Result<&Log, &str>) -> Vec<Job> {
    let source = cron::Source {
        name: "x",
        user,
        changed: Some(at("2026-01-01T00:00:00Z")),
        strict,
    };
    let known = |u: &str| matches!(u, "root" | "me");
    cron::jobs(text, &source, known, log, at(NOW), &TimeZone::UTC)
}

/// cron's log from `from` on, with these starts by root.
fn log(from: &str, starts: &[(&str, &str)]) -> Log {
    let mut log = Log::default();
    log.add(at(from), None, "(CRON) INFO (Running @reboot jobs)");
    for (time, command) in starts {
        log.add(at(time), Some(1), &format!("(root) CMD ({command})"));
    }
    log
}

#[test]
fn crontab_lines_are_read_and_the_rest_skipped() {
    let text = "# a comment\nPATH=/usr/bin\nMAILTO = \"\"\n\n\
                */5 * * * * /usr/bin/true --quiet\n@daily FOO=1 backup\n";
    let jobs = crontab(text, true, Some("me"), Err("no log"));
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0].name, "x:5");
    assert_eq!(jobs[0].command, "/usr/bin/true --quiet");
    assert_eq!(jobs[1].command, "FOO=1 backup");
    // without a record, a job that looks all right is not called fine
    assert_eq!(jobs[1].status, Status::Unknown);
    assert_eq!(jobs[1].reasons, ["no log"]);
}

#[test]
fn system_crontabs_name_a_user_before_the_command() {
    let jobs = crontab(
        "17 *\t* * *  root\trun-parts  /etc/x\n",
        true,
        None,
        Err(""),
    );
    assert_eq!(jobs[0].command, "run-parts  /etc/x");
}

#[test]
fn one_bad_line_makes_debians_cron_ignore_the_whole_file() {
    for (text, why) in [
        (
            "* * * * * root a\n61 * * * * root b\n",
            "line 2: \"61\" is not a minute",
        ),
        (
            "* * * * * root a\n* * * * * /bin/b c\n",
            "no account \"/bin/b\"",
        ),
        (
            "* * * * * root a\n* * * * * root b",
            "does not end with a line break",
        ),
    ] {
        let jobs = crontab(text, true, None, Err(""));
        assert_eq!(jobs.len(), 1, "{text}");
        assert_eq!(jobs[0].status, Status::Broken);
        assert!(jobs[0].reasons[0].contains(why), "{:?}", jobs[0].reasons);
    }
    // other versions of cron only leave out the line
    let jobs = crontab(
        "* * * * * root a\n61 * * * * root b\n",
        false,
        None,
        Err(""),
    );
    assert_eq!(jobs[0].status, Status::Unknown);
    assert_eq!(jobs[1].status, Status::Broken);
    // a comment at the end without a line break loses no job
    let jobs = crontab("* * * * * root a\n# end", true, None, Err(""));
    assert_eq!(jobs[0].status, Status::Unknown);
}

#[test]
fn a_cron_job_is_judged_by_crons_own_log() {
    // NOW is 2026-12-10 12:00
    let daily = "30 3 * * * root backup\n";
    let status = |text: &str, l: &Log| crontab(text, true, None, Ok(l)).remove(0);
    let ran = log(
        "2026-11-01T00:00:00Z",
        &[("2026-12-10T03:30:01Z", "backup")],
    );
    assert_eq!(status(daily, &ran).status, Status::Ran);
    assert_eq!(
        status(daily, &ran).last_run,
        Some(at("2026-12-10T03:30:01Z"))
    );
    // one missed turn is no alarm, two are
    let once = log(
        "2026-11-01T00:00:00Z",
        &[("2026-12-09T03:30:01Z", "backup")],
    );
    assert_eq!(status(daily, &once).status, Status::Ran);
    let stopped = log(
        "2026-11-01T00:00:00Z",
        &[("2026-12-07T03:30:01Z", "backup")],
    );
    let job = status(daily, &stopped);
    assert_eq!(job.status, Status::Late);
    assert!(
        job.reasons[0].contains("last started 3 days ago"),
        "{:?}",
        job.reasons
    );
    let never = log("2026-11-01T00:00:00Z", &[("2026-12-10T03:30:01Z", "other")]);
    assert_eq!(status(daily, &never).status, Status::Late);
    // the log does not go back far enough to know
    let short = log("2026-12-09T12:00:00Z", &[]);
    assert_eq!(status(daily, &short).status, Status::Unknown);
    assert!(status(daily, &short).reasons[0].contains("too short to tell"));
    // a monthly job that was not due twice since the log began
    assert_eq!(
        status("0 0 1 * * root backup\n", &never).status,
        Status::Unknown
    );
    // a clock change moves a run by an hour
    let moved = log(
        "2026-11-01T00:00:00Z",
        &[("2026-12-09T02:30:01Z", "backup")],
    );
    assert_eq!(status(daily, &moved).status, Status::Ran);
}

#[test]
fn a_crontab_changed_today_is_not_late() {
    let l = log("2026-11-01T00:00:00Z", &[]);
    let source = cron::Source {
        name: "x",
        changed: Some(at("2026-12-10T09:00:00Z")),
        ..cron::Source::default()
    };
    let jobs = cron::jobs(
        "30 3 * * * root a\n",
        &source,
        |_| true,
        Ok(&l),
        at(NOW),
        &TimeZone::UTC,
    );
    assert_eq!(jobs[0].status, Status::Unknown);
    assert!(
        jobs[0].reasons[0].contains("changed 3 hours ago"),
        "{:?}",
        jobs[0].reasons
    );
}

#[test]
fn a_failure_in_crons_log_is_a_failure() {
    let mut l = log(
        "2026-11-01T00:00:00Z",
        &[("2026-12-10T03:30:01Z", "backup")],
    );
    let failed = "(CRON) error (grandchild #1 failed with exit status 3)";
    l.add(at("2026-12-10T03:31:00Z"), Some(9), failed);
    let job = crontab("30 3 * * * root backup\n", true, None, Ok(&l)).remove(0);
    assert_eq!(job.status, Status::Failing);
    assert!(job.reasons[0].contains("exit code 3"));
}

#[test]
fn the_shared_form_has_one_kind_for_each_status() {
    let mut job = Job::new("a\u{1b}[2J", "cron");
    job.find(Status::Late, "why");
    let f = job.to_core();
    assert_eq!(
        (f.kind, f.severity),
        ("job-late", kindware_core::Severity::High)
    );
    assert!(!f.subject.contains('\u{1b}'));
}

fn unit(text: &str) -> systemd::Unit {
    systemd::units(text).remove(0)
}

#[test]
fn a_failed_service_behind_a_working_timer_is_failing() {
    let timer = unit("Id=a.timer\nUnit=a.service\nActiveState=active\nUnitFileState=enabled\n");
    let service = unit("Id=a.service\nResult=exit-code\nExecMainStatus=3\nActiveState=failed\n");
    let job = systemd::judge_timer(&timer, Some(&service), None, at(NOW));
    assert_eq!(job.status, Status::Failing);
    assert_eq!(job.reasons, ["the last run failed: exit code 3"]);
}

#[test]
fn an_inactive_timer_is_broken_only_if_it_was_meant_to_run() {
    let service = unit("Id=a.service\nResult=success\n");
    let judge = |text| systemd::judge_timer(&unit(text), Some(&service), None, at(NOW)).status;
    let enabled = "Id=a.timer\nActiveState=inactive\nUnitFileState=enabled\n";
    assert_eq!(judge(enabled), Status::Broken);
    assert_eq!(
        judge("Id=a.timer\nActiveState=inactive\nUnitFileState=disabled\n"),
        Status::Off
    );
    let skipped = format!("{enabled}ConditionResult=no\nConditionTimestamp=Thu 2026-12-10\n");
    assert_eq!(
        systemd::judge_timer(&unit(&skipped), Some(&service), None, at(NOW)).status,
        Status::Off
    );
}

#[test]
fn robocopy_codes_below_8_mean_it_worked() {
    let mut task = daily(Some("2026-12-10T02:00:00Z"), 3);
    task.actions.push(Action {
        execute: "robocopy.exe".into(),
        arguments: r"C:\Photos D:\Backup /MIR".into(),
    });
    assert_eq!(status(&task), Status::Ok);
    task.result = 8;
    assert_eq!(status(&task), Status::Failing);
}

#[test]
fn a_timetabled_task_that_never_finishes_is_late() {
    let mut task = daily(Some("2026-12-10T02:00:00Z"), 0x41301);
    task.state = "Running".into();
    assert_eq!(status(&task), Status::Ok);
    task.last = Some(at("2026-12-01T02:00:00Z"));
    let job = windows::judge(&task, at(NOW));
    assert_eq!(job.status, Status::Late);
    assert!(job.reasons[0].contains("has been running for 9 days"));
}

#[test]
fn a_late_task_says_when_it_does_not_catch_up() {
    let mut task = daily(Some("2026-11-20T02:00:00Z"), 0);
    assert_eq!(windows::judge(&task, at(NOW)).reasons.len(), 2);
    task.catchup = true;
    assert_eq!(windows::judge(&task, at(NOW)).reasons.len(), 1);
}

#[test]
fn powershell_scripts_are_found_after_file_whatever_comes_before() {
    let args = files::words(r#"-NoProfile -ExecutionPolicy Bypass -File "/opt/my jobs/run.ps1""#);
    assert_eq!(
        files::script_in("pwsh", &args),
        Some("/opt/my jobs/run.ps1")
    );
    let args = files::words("-ExecutionPolicy Bypass -Command Get-Date");
    assert_eq!(files::script_in("powershell.exe", &args), None);
    let args = files::words("//B //Nologo /opt/job.vbs");
    assert_eq!(files::script_in("wscript.exe", &args), Some("/opt/job.vbs"));
}
