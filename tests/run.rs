//! Real runs of `overdue run`, each with a folder of its own for the records.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

struct Place(PathBuf);

impl Place {
    fn new(name: &str) -> Place {
        let folder =
            std::env::temp_dir().join(format!("overdue-run-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir(&folder).unwrap();
        Place(folder)
    }

    fn overdue(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_overdue"));
        command
            .args(arguments)
            .env("OVERDUE_STATE", self.0.join("state"))
            .stdin(Stdio::null());
        command
    }

    /// `overdue run --name job OPTIONS -- SHELL SCRIPT`
    fn job(&self, options: &[&str], script: &str) -> Command {
        let mut command = self.overdue(&["run", "--name", "job"]);
        command.args(options).arg("--");
        if cfg!(windows) {
            command.args(["cmd", "/d", "/c", script]);
        } else {
            command.args(["sh", "-c", script]);
        }
        command
    }

    fn record(&self) -> serde_json::Value {
        let text = std::fs::read(self.0.join("state").join("job-job.json")).unwrap();
        serde_json::from_slice(&text).unwrap()
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn code(output: &Output) -> i32 {
    output.status.code().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace('\r', "")
}

/// Longer than any test waits.
fn sleep() -> &'static str {
    if cfg!(windows) {
        "ping -n 60 127.0.0.1"
    } else {
        "sleep 60"
    }
}

#[test]
fn quiet_when_it_works_and_loud_when_it_fails() {
    let place = Place::new("loud");
    let good = place.job(&[], "echo hello").output().unwrap();
    assert_eq!(
        (code(&good), good.stdout.len(), good.stderr.len()),
        (0, 0, 0)
    );
    let record = place.record();
    assert_eq!(record["runs"][0]["ok"], true);
    assert_eq!(record["output"][0], "hello");
    assert!(record["running"].is_null());

    let shown = place.job(&["--show"], "echo hello").output().unwrap();
    assert_eq!(text(&shown.stdout), "hello\n");

    let bad = place
        .job(&[], "echo one&& echo two>&2&& exit 3")
        .output()
        .unwrap();
    assert_eq!(code(&bad), 3);
    let printed = text(&bad.stdout);
    assert!(
        printed.starts_with("one") && printed.contains("two"),
        "{printed}"
    );
    assert!(text(&bad.stderr).contains("\"job\" failed (exit code 3)"));
    assert_eq!(place.record()["failed_in_row"], 1);

    let secret = place.job(&["--no-output"], "echo secret").output().unwrap();
    assert_eq!(code(&secret), 0);
    assert_eq!(place.record()["output"].as_array().unwrap().len(), 0);
    assert_eq!(place.record()["failed_in_row"], 0);
}

#[test]
fn codes_that_mean_it_worked() {
    let place = Place::new("codes");
    assert_eq!(
        code(&place.job(&["--ok", "0,24"], "exit 24").output().unwrap()),
        0
    );
    assert_eq!(
        code(&place.job(&["--ok", "0-7"], "exit 8").output().unwrap()),
        8
    );
    let none = place
        .overdue(&["run", "-n", "job", "--", "overdue-no-such-program"])
        .output()
        .unwrap();
    assert_eq!(code(&none), 127);
    assert!(text(&none.stderr).contains("there is no program overdue-no-such-program"));
    // refused before anything runs
    for wrong in [
        &["run", "--name", "a/b", "--", "x"][..],
        &["run", "--", "x"],
        &["run", "--name", "a"],
        &["run", "--name", "a", "--timeout", "5", "--", "x"],
    ] {
        assert_eq!(
            code(&place.overdue(wrong).output().unwrap()),
            2,
            "{wrong:?}"
        );
    }
}

#[test]
fn tries_again() {
    let place = Place::new("retry");
    let mark = place.0.join("mark");
    let script = if cfg!(windows) {
        "if exist mark (exit 0) else (echo x>mark& exit 1)"
    } else {
        "test -e mark || { echo x > mark; exit 1; }"
    };
    let output = place
        .job(&["--retry", "2", "--wait", "1s"], script)
        .current_dir(&place.0)
        .output()
        .unwrap();
    assert_eq!(code(&output), 0, "{}", text(&output.stderr));
    assert!(mark.exists());
    assert!(text(&output.stderr).contains("try 2 of 3 follows"));
    // one turn, whatever number of tries it took
    assert_eq!(place.record()["runs"].as_array().unwrap().len(), 1);
}

#[test]
fn ends_a_job_that_hangs_with_all_it_started() {
    let place = Place::new("hang");
    let clock = Instant::now();
    // the sleep is a grandchild, and holds the pipe open while it lives
    let script = format!("echo begun&& {}&& echo never", sleep());
    let output = place.job(&["--timeout", "2s"], &script).output().unwrap();
    assert_eq!(code(&output), 124);
    assert!(
        clock.elapsed() < Duration::from_secs(9),
        "{:?}",
        clock.elapsed()
    );
    assert_eq!(place.record()["runs"][0]["end"], "timeout");
    assert_eq!(text(&output.stdout).lines().next(), Some("begun"));
}

#[test]
fn a_turn_is_left_out_while_the_one_before_runs() {
    let place = Place::new("overlap");
    // it runs until the test lets it end, however slow the machine is
    let script = if cfg!(windows) {
        "for /l %i in (1,1,300) do if exist end (exit 0) else ping -n 2 127.0.0.1 >nul"
    } else {
        "while [ ! -e end ]; do sleep 0.1; done"
    };
    let mut first = place
        .job(&["--timeout", "5m"], script)
        .current_dir(&place.0)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let clock = Instant::now();
    while !place.0.join("state").join("job-job.json").exists() {
        assert!(clock.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(20));
    }
    let second = place.job(&[], "echo hi").output().unwrap();
    assert_eq!(code(&second), 75);
    assert!(text(&second.stderr).contains("still running"));
    let busy = place.overdue(&["job", "--json"]).output().unwrap();
    assert!(
        text(&busy.stdout).contains("1 turn was left out"),
        "{}",
        text(&busy.stdout)
    );
    assert_eq!(
        code(&place.overdue(&["forget", "job"]).output().unwrap()),
        2
    );
    std::fs::write(place.0.join("end"), "").unwrap();
    assert!(first.wait().unwrap().success());
    assert_eq!(place.record()["runs"].as_array().unwrap().len(), 1);
}

#[test]
fn killed_in_the_middle_is_noticed() {
    let place = Place::new("killed");
    let mut first = place
        .job(&["--timeout", "20s"], sleep())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let clock = Instant::now();
    while !place.0.join("state").join("job-job.json").exists() {
        assert!(clock.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(20));
    }
    first.kill().unwrap();
    first.wait().unwrap();
    let look = place.overdue(&["job", "--json"]).output().unwrap();
    assert!(
        text(&look.stdout).contains("was cut off"),
        "{}",
        text(&look.stdout)
    );
    assert!(text(&look.stdout).contains("\"failing\""));
    // and the next turn is not held up by it
    assert_eq!(code(&place.job(&[], "exit 0").output().unwrap()), 0);
    assert_eq!(
        code(&place.overdue(&["forget", "job"]).output().unwrap()),
        0
    );
    assert_eq!(
        code(&place.overdue(&["forget", "job"]).output().unwrap()),
        2
    );
}

#[test]
fn the_job_runs_even_when_nothing_can_be_written() {
    let place = Place::new("nowhere");
    // a file where the folder should be
    std::fs::write(place.0.join("state"), "x").unwrap();
    let output = place.job(&["--show"], "echo ran").output().unwrap();
    assert_eq!((code(&output), text(&output.stdout)), (0, "ran\n".into()));
    assert!(text(&output.stderr).contains("the job runs anyway"));
}

#[test]
fn a_damaged_record_is_replaced() {
    let place = Place::new("damaged");
    std::fs::create_dir(place.0.join("state")).unwrap();
    std::fs::write(place.0.join("state").join("job-job.json"), "{\"na").unwrap();
    assert_eq!(code(&place.job(&[], "exit 0").output().unwrap()), 0);
    assert_eq!(place.record()["runs"].as_array().unwrap().len(), 1);
}

#[cfg(unix)]
#[test]
fn told_to_stop_it_stops_the_job_too() {
    let place = Place::new("stop");
    let mut first = place
        .job(
            &[],
            "trap 'echo tidy > tidied; exit 0' TERM; sleep 60 & wait",
        )
        .current_dir(&place.0)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_secs(1));
    let pid = first.id().to_string();
    assert!(Command::new("kill").arg(&pid).status().unwrap().success());
    assert_eq!(first.wait().unwrap().code(), Some(143));
    assert!(place.0.join("tidied").exists());
    assert_eq!(place.record()["runs"][0]["end"], "stopped");
    let mode = std::os::unix::fs::PermissionsExt::mode(
        &std::fs::metadata(place.0.join("state/job-job.json"))
            .unwrap()
            .permissions(),
    );
    assert_eq!(mode & 0o777, 0o600);
}

#[cfg(unix)]
#[test]
fn a_job_left_in_the_background_is_not_waited_for() {
    let place = Place::new("background");
    let clock = Instant::now();
    let output = place.job(&[], "sleep 8 & echo started").output().unwrap();
    assert_eq!(code(&output), 0);
    assert!(clock.elapsed() < Duration::from_secs(6));
}
