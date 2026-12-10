use jiff::Timestamp;
use overdue::windows::{Action, Task, Trigger};
use overdue::{Status, cron, files, systemd, windows};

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

#[test]
fn crontab_lines_are_read_and_the_rest_skipped() {
    let text = "# a comment\nPATH=/usr/bin\nMAILTO = \"\"\n\n\
                */5 * * * * /usr/bin/true --quiet\n@daily FOO=1 backup\n";
    let jobs = cron::jobs(text, "crontab", false);
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0].name, "crontab:5");
    assert_eq!(jobs[0].command, "/usr/bin/true --quiet");
    assert_eq!(jobs[1].command, "FOO=1 backup");
    // cron keeps no results, so a job that looks all right is not called fine.
    assert_eq!(jobs[1].status, Status::Unknown);
}

#[test]
fn system_crontabs_name_a_user_before_the_command() {
    let jobs = cron::jobs("17 * * * * root run-parts /etc/cron.hourly", "x", true);
    assert_eq!(jobs[0].command, "run-parts /etc/cron.hourly");
}

fn unit(text: &str) -> systemd::Unit {
    systemd::units(text).remove(0)
}

#[test]
fn a_failed_service_behind_a_working_timer_is_failing() {
    let timer = unit("Id=a.timer\nUnit=a.service\nActiveState=active\nUnitFileState=enabled\n");
    let service = unit("Id=a.service\nResult=exit-code\nExecMainStatus=3\nActiveState=failed\n");
    let job = systemd::judge_timer(&timer, Some(&service), at(NOW));
    assert_eq!(job.status, Status::Failing);
    assert_eq!(job.reasons, ["the last run failed: exit code 3"]);
}

#[test]
fn an_inactive_timer_is_broken_only_if_it_was_meant_to_run() {
    let service = unit("Id=a.service\nResult=success\n");
    let judge = |text| systemd::judge_timer(&unit(text), Some(&service), at(NOW)).status;
    let enabled = "Id=a.timer\nActiveState=inactive\nUnitFileState=enabled\n";
    assert_eq!(judge(enabled), Status::Broken);
    assert_eq!(
        judge("Id=a.timer\nActiveState=inactive\nUnitFileState=disabled\n"),
        Status::Off
    );
    let skipped = format!("{enabled}ConditionResult=no\nConditionTimestamp=Thu 2026-12-10\n");
    assert_eq!(
        systemd::judge_timer(&unit(&skipped), Some(&service), at(NOW)).status,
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
