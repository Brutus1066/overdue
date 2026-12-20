use anstream::{eprintln, println};
use anstyle::{AnsiColor, Style};
use clap::Parser;
use jiff::{Timestamp, tz::TimeZone};
use overdue::{Job, Scan, Status, ago};
use std::process::ExitCode;

/// Which of your scheduled jobs have quietly stopped working?
///
/// Reads Windows Task Scheduler, or systemd timers and cron, and looks at the files your jobs
/// should keep making. Changes nothing and uses no network.
///
/// Exit code: 0 nothing wrong, 1 something is, 2 something could not be checked.
#[derive(Parser)]
#[command(version, about, long_about)]
struct Args {
    /// Show only jobs whose name contains this, with their details
    name: Option<String>,
    /// List every job, not just the ones with a problem
    #[arg(short, long)]
    all: bool,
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
}

/// Task names and commands come from whoever made the task. Control characters
/// in them could otherwise rewrite what is on the screen.
fn clean(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => '?',
            c if c.is_control() => '?',
            c => c,
        })
        .collect()
}

fn style(status: Status) -> Style {
    let colour = match status {
        Status::Broken | Status::Failing => AnsiColor::Red,
        Status::Late => AnsiColor::Yellow,
        Status::Ok | Status::Ran => AnsiColor::Green,
        Status::Unknown | Status::Off => AnsiColor::BrightBlack,
    };
    Style::new().fg_color(Some(colour.into())).bold()
}

fn print(job: &Job, details: bool, now: Timestamp) {
    let s = style(job.status);
    println!("{s}{:<10}{s:#}  {}", job.status.label(), clean(&job.name));
    for reason in &job.reasons {
        println!("            {}", clean(reason));
    }
    if !details {
        return;
    }
    if !job.command.is_empty() {
        println!("            runs: {}", clean(&job.command));
    }
    println!("            from: {}", job.source);
    if let Some(last) = job.last_run {
        println!("            last run: {}", ago(last, now));
    }
    if let Some(next) = job.next_run.filter(|n| *n > now) {
        let local = next.to_zoned_datetime(TimeZone::system());
        println!("            next run: {}", local.strftime("%Y-%m-%d %H:%M"));
    }
}

fn exit(scan: &Scan) -> ExitCode {
    if scan.jobs.iter().any(|j| j.status.is_problem()) {
        ExitCode::from(1)
    } else if scan.errors.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(2)
    }
}

fn main() -> ExitCode {
    let args = Args::parse();
    let mut scan = overdue::scan(args.system, &args.fresh);
    let has = |job: &Job, text: &str| job.name.to_lowercase().contains(&text.to_lowercase());
    scan.jobs.retain(|j| !args.ignore.iter().any(|i| has(j, i)));
    if let Some(name) = &args.name {
        scan.jobs.retain(|j| has(j, name));
        if scan.jobs.is_empty() && scan.errors.is_empty() {
            eprintln!("No job has \"{}\" in its name.", clean(name));
            return ExitCode::from(2);
        }
    }

    if args.json {
        match serde_json::to_string_pretty(&scan) {
            Ok(text) => println!("{text}"),
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::from(2);
            }
        }
        return exit(&scan);
    }

    let details = args.name.is_some();
    if args.jsonl {
        for job in &scan.jobs {
            if details || args.all || job.status.is_problem() {
                println!("{}", job.to_core().json());
            }
        }
        for error in &scan.errors {
            eprintln!("not checked: {}", clean(error));
        }
        return exit(&scan);
    }

    let now = Timestamp::now();
    for job in &scan.jobs {
        if details || args.all || job.status.is_problem() {
            print(job, details, now);
        }
    }
    for error in &scan.errors {
        let s = style(Status::Late);
        println!("{s}NOT CHECKED{s:#} {}", clean(error));
    }

    if !details {
        let count = |status| scan.jobs.iter().filter(|j| j.status == status).count();
        let problems = scan.jobs.iter().filter(|j| j.status.is_problem()).count();
        println!(
            "\n{} jobs: {problems} with problems, {} fine, {} started on time, {} off, {} that cannot be judged.",
            scan.jobs.len(),
            count(Status::Ok),
            count(Status::Ran),
            count(Status::Off),
            count(Status::Unknown),
        );
        if cfg!(windows) && !args.system {
            println!("Windows' own tasks are left out (--system shows them).");
        }
    }
    exit(&scan)
}
