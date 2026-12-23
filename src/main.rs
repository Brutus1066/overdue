use clap::{Args as ClapArgs, Parser, Subcommand};
use jiff::Timestamp;
use kindware_core::{exit, text::plain};
use overdue::record::{self, Store};
use overdue::report::{self, Show};
use overdue::run::{self, codes};
use overdue::{Job, demo, time_span};
use std::ffi::OsString;
use std::io::Write;
use std::ops::RangeInclusive;
use std::process::ExitCode;
use std::time::Duration;

/// Which of your scheduled jobs have quietly stopped working?
///
/// Reads Windows Task Scheduler, or systemd timers and cron, and looks at the files your jobs
/// should keep making. Changes nothing and uses no network.
#[derive(Parser)]
#[command(
    version,
    about,
    long_about,
    args_conflicts_with_subcommands = true,
    disable_help_subcommand = true,
    after_help = "Examples:
  overdue                      the jobs with a problem
  overdue backup               all about the jobs with \"backup\" in their name
  overdue --fresh /backup=2d   also: is there a new backup, and is it a real one?
  sudo overdue                 Linux: with cron's log and everybody's jobs
  overdue --demo               made-up jobs, to see what it finds
  overdue run --name backup -- /opt/backup.sh
                               in a crontab: run it and write down how it went

Exit codes: 0 nothing wrong, 1 something is, 2 something could not be checked."
)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,
    /// Show only jobs whose name contains this, with their details
    name: Option<String>,
    /// List every job, not just the ones with a problem
    #[arg(short, long)]
    all: bool,
    /// Print nothing when nothing is wrong, for use in a scheduled job
    #[arg(short, long, conflicts_with_all = ["all", "json", "jsonl"])]
    quiet: bool,
    /// Windows: include the tasks that come with Windows
    #[arg(long)]
    system: bool,
    /// Leave out jobs whose name contains this (may be repeated)
    #[arg(short, long, value_name = "TEXT")]
    ignore: Vec<String>,
    /// Also check that the newest file in PATH is younger than AGE (m, h, d, w), not empty, and
    /// not far smaller than the ones before, such as /backup=2d (may be repeated)
    #[arg(short, long, value_name = "PATH=AGE")]
    fresh: Vec<overdue::fresh::Rule>,
    /// Print JSON
    #[arg(long, conflicts_with = "jsonl")]
    json: bool,
    /// Print one JSON object per job, in the form all Kindware tools share
    #[arg(long)]
    jsonl: bool,
    /// Show made-up jobs instead of the ones on this computer
    #[arg(long, conflicts_with_all = ["system", "fresh"])]
    demo: bool,
}

#[derive(Subcommand)]
enum Command {
    /// Run a job and write down how it went; put it in front of a command in a crontab
    ///
    /// The job runs even when nothing can be written down. It prints nothing when the job
    /// worked, so that cron only sends mail when it failed. A turn is left out while the one
    /// before is still running.
    Run(RunArgs),
    /// Remove what `overdue run` wrote down about a job
    Forget {
        #[arg(value_parser = record::name)]
        name: String,
    },
}

#[derive(ClapArgs)]
#[command(
    after_help = "Exit codes: the job's own, or 0 when --ok lists it. 124 it took longer than --timeout,
126 it cannot be started, 127 there is no such program, 75 the run before is still going."
)]
struct RunArgs {
    /// What to call the job; letters, digits, dots, - and _
    #[arg(short, long, value_parser = record::name)]
    name: String,
    /// End it, and all it started, when it takes longer, such as 2h
    #[arg(short, long, value_name = "TIME", value_parser = time)]
    timeout: Option<Duration>,
    /// Try again this many times when it fails
    #[arg(short, long, value_name = "N", default_value_t = 0, value_parser = clap::value_parser!(u32).range(0..=100))]
    retry: u32,
    /// Time between tries
    #[arg(short, long, value_name = "TIME", default_value = "1m", value_parser = time)]
    wait: Duration,
    /// Exit codes that mean it worked, such as 0,24 for rsync or 0-7 for robocopy
    #[arg(long, value_name = "CODES", value_delimiter = ',', default_value = "0", value_parser = codes)]
    ok: Vec<RangeInclusive<i32>>,
    /// How often it should run, such as 1d, for schedulers overdue cannot read
    #[arg(short, long, value_name = "TIME", value_parser = time)]
    every: Option<Duration>,
    /// Pass on what it prints as it comes, also when it works
    #[arg(short, long)]
    show: bool,
    /// Do not write down the last lines it prints
    #[arg(long)]
    no_output: bool,
    /// The command and its arguments, after --
    #[arg(last = true, required = true)]
    command: Vec<OsString>,
}

fn time(text: &str) -> Result<Duration, String> {
    time_span(text)
        .map(|d| d.unsigned_abs())
        .ok_or_else(|| "write a time as 90s, 15m, 2h, 1d or 1w".into())
}

/// Exit codes outside 0 to 255 exist on Windows only, where they can be passed on whole.
fn end_with(code: i32) -> ExitCode {
    match u8::try_from(code) {
        Ok(code) => ExitCode::from(code),
        Err(_) => std::process::exit(code),
    }
}

fn forget(name: &str) -> ExitCode {
    match Store::own().and_then(|s| s.forget(name)) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => {
            note(&format!("Nothing is written down about \"{name}\"."));
            exit::could_not_run()
        }
        Err(e) => {
            note(&format!("\"{name}\" was not removed: {e}"));
            exit::could_not_run()
        }
    }
}

fn note(text: &str) {
    let _ = writeln!(anstream::stderr(), "{}", plain(text));
}

fn main() -> ExitCode {
    let args = Args::parse();
    match args.command {
        Some(Command::Run(r)) => {
            let options = run::Options {
                name: r.name,
                command: r.command,
                every: r.every,
                timeout: r.timeout,
                retries: r.retry,
                wait: r.wait,
                ok: r.ok,
                show: r.show,
                no_output: r.no_output,
            };
            return end_with(run::run(&options, Store::own()));
        }
        Some(Command::Forget { name }) => return forget(&name),
        None => {}
    }
    let now = Timestamp::now();
    let mut scan = if args.demo {
        demo::scan(now)
    } else {
        overdue::scan(args.system, &args.fresh)
    };
    let has = |job: &Job, text: &str| job.name.to_lowercase().contains(&text.to_lowercase());
    scan.jobs.retain(|j| !args.ignore.iter().any(|i| has(j, i)));
    let left_out = cfg!(windows) && !args.system && !args.demo;
    if let Some(name) = &args.name {
        scan.jobs.retain(|j| has(j, name));
        if scan.jobs.is_empty() && scan.errors.is_empty() {
            note(&format!("No job has \"{name}\" in its name."));
            if left_out {
                note("Windows' own tasks were left out (--system includes them).");
            }
            return exit::could_not_run();
        }
    }

    let details = args.name.is_some();
    let text = if args.json {
        match serde_json::to_string_pretty(&scan) {
            Ok(text) => text + "\n",
            Err(e) => {
                note(&e.to_string());
                return exit::could_not_run();
            }
        }
    } else if args.jsonl {
        for error in &scan.errors {
            note(&format!("not checked: {error}"));
        }
        scan.jobs
            .iter()
            .filter(|j| details || args.all || j.status.is_problem())
            .map(|j| format!("{}\n", j.to_core().json()))
            .collect()
    } else {
        let show = Show {
            all: args.all,
            details,
            quiet: args.quiet,
            left_out,
        };
        report::text(&scan, show, now)
    };
    // Whoever reads this may stop early, such as `head`. The exit code still counts.
    let mut out = anstream::stdout().lock();
    let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());

    let problem = scan.jobs.iter().any(|j| j.status.is_problem());
    exit::summary(problem, !scan.errors.is_empty(), false)
}
