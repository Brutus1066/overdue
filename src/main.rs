use clap::Parser;
use jiff::Timestamp;
use kindware_core::{exit, text::plain};
use overdue::report::{self, Show};
use overdue::{Job, demo};
use std::io::Write;
use std::process::ExitCode;

/// Which of your scheduled jobs have quietly stopped working?
///
/// Reads Windows Task Scheduler, or systemd timers and cron, and looks at the files your jobs
/// should keep making. Changes nothing and uses no network.
#[derive(Parser)]
#[command(
    version,
    about,
    long_about,
    after_help = "Examples:
  overdue                      the jobs with a problem
  overdue backup               all about the jobs with \"backup\" in their name
  overdue --fresh /backup=2d   also: is there a new backup, and is it a real one?
  sudo overdue                 Linux: with cron's log and everybody's jobs
  overdue --demo               made-up jobs, to see what it finds

Exit codes: 0 nothing wrong, 1 something is, 2 something could not be checked."
)]
struct Args {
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

fn note(text: &str) {
    let _ = writeln!(anstream::stderr(), "{}", plain(text));
}

fn main() -> ExitCode {
    let args = Args::parse();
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
