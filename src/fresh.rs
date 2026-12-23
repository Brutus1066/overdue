//! A job can end with success and have done nothing. What it was meant to make tells: is
//! there a file, is it recent, and is it about as big as the ones before?

use crate::{Job, Status, ago, interval};
use jiff::{SignedDuration, Timestamp};
use std::path::{Path, PathBuf};

/// `--fresh PATH=AGE`: the newest file in PATH must be younger than AGE.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub path: PathBuf,
    pub within: SignedDuration,
}

impl std::str::FromStr for Rule {
    type Err = String;

    fn from_str(text: &str) -> Result<Rule, String> {
        let example = "write it as PATH=AGE, such as /backup=2d (m, h, d or w)";
        // a path may contain `=` itself
        let (path, age) = text.rsplit_once('=').ok_or(example)?;
        let split = age.len() - age.chars().last().map_or(0, char::len_utf8);
        let (n, unit) = age.split_at(split);
        let minutes = match unit {
            "m" => 1,
            "h" => 60,
            "d" => 60 * 24,
            "w" => 60 * 24 * 7,
            _ => return Err(example.into()),
        };
        let n: i64 = n
            .parse()
            .ok()
            .filter(|n| (1..=5000).contains(n))
            .ok_or(example)?;
        if path.is_empty() {
            return Err(example.into());
        }
        Ok(Rule {
            path: path.into(),
            within: SignedDuration::from_mins(n * minutes),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub path: PathBuf,
    pub changed: Timestamp,
    pub size: u64,
}

/// More than this is not a folder of results but a whole disk.
const MOST: usize = 200_000;

/// Every file under `path`, without following links.
fn files(path: &Path) -> Result<Vec<Found>, String> {
    let error = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    let mut found = Vec::new();
    let mut add = |path: PathBuf, m: &std::fs::Metadata| {
        if let Some(changed) = m.modified().ok().and_then(|t| Timestamp::try_from(t).ok()) {
            found.push(Found {
                path,
                changed,
                size: m.len(),
            });
        }
        found.len()
    };
    let top = std::fs::metadata(path).map_err(|e| error(path, e))?;
    if top.is_file() {
        add(path.to_path_buf(), &top);
        return Ok(found);
    }
    let mut folders = vec![path.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).map_err(|e| error(&folder, e))? {
            let entry = entry.map_err(|e| error(&folder, e))?;
            let m = match entry.metadata() {
                Ok(m) => m,
                // removed while we were looking
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(error(&entry.path(), e)),
            };
            if m.is_dir() {
                folders.push(entry.path());
            } else if m.is_file() && add(entry.path(), &m) > MOST {
                return Err(format!(
                    "{}: more than {MOST} files; name a smaller folder",
                    path.display()
                ));
            }
        }
    }
    Ok(found)
}

pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let mut n = bytes as f64;
    let mut unit = 0;
    while n >= 1000.0 && unit < UNITS.len() - 1 {
        n /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} bytes")
    } else {
        format!("{n:.1} {}", UNITS[unit])
    }
}

pub fn judge(rule: &Rule, mut files: Vec<Found>, now: Timestamp) -> Job {
    let mut job = Job::new(rule.path.to_string_lossy(), "files");
    // A date in the future would hide for good that nothing new arrives.
    let soon = now + SignedDuration::from_hours(24);
    let any = !files.is_empty();
    files.retain(|f| f.changed <= soon);
    if any && files.is_empty() {
        job.find(Status::Unknown, "all its files have a date in the future");
        return job;
    }
    files.sort_by(|a, b| b.changed.cmp(&a.changed).then(a.path.cmp(&b.path)));
    let Some(newest) = files.first() else {
        job.find(Status::Broken, "there is no file in it");
        return job;
    };
    job.last_run = Some(newest.changed);
    let name = |f: &Found| {
        let n = f.path.file_name().unwrap_or(f.path.as_os_str());
        n.to_string_lossy().into_owned()
    };
    if now.duration_since(newest.changed) > rule.within {
        job.find(
            Status::Late,
            format!(
                "its newest file ({}) is from {}, and there should be one {}",
                name(newest),
                ago(newest.changed, now),
                interval(rule.within)
            ),
        );
    }
    if newest.size == 0 {
        job.find(
            Status::Failing,
            format!("its newest file ({}) is empty", name(newest)),
        );
        return job;
    }
    // A failed dump leaves a tiny file. Compare with its older siblings of the same kind.
    let mut before: Vec<u64> = files[1..]
        .iter()
        .filter(|f| {
            f.path.parent() == newest.path.parent() && f.path.extension() == newest.path.extension()
        })
        .take(5)
        .map(|f| f.size)
        .collect();
    before.sort_unstable();
    if before.len() >= 3 {
        let usual = before[before.len() / 2];
        if newest.size < usual / 10 {
            job.find(
                Status::Failing,
                format!(
                    "its newest file ({}) has only {}, and the ones before about {}",
                    name(newest),
                    size(newest.size),
                    size(usual)
                ),
            );
        }
    }
    job
}

/// Looks at one rule. A folder that is not there is a finding; one that cannot be read is an
/// error, because nothing is known about it then.
pub fn check(rule: &Rule, now: Timestamp) -> Result<Job, String> {
    if matches!(rule.path.try_exists(), Ok(false)) {
        let mut job = Job::new(rule.path.to_string_lossy(), "files");
        job.find(Status::Broken, "it does not exist");
        return Ok(job);
    }
    files(&rule.path).map(|f| judge(rule, f, now))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: &str = "2026-12-20T12:00:00Z";

    fn dumps(v: &[(&str, &str, u64)]) -> Job {
        let found = v
            .iter()
            .map(|(p, t, size)| Found {
                path: p.into(),
                changed: t.parse().unwrap(),
                size: *size,
            })
            .collect();
        judge(&"b=2d".parse().unwrap(), found, NOW.parse().unwrap())
    }

    #[test]
    fn rules() {
        let r: Rule = r"D:\a=b=36h".parse().unwrap();
        assert_eq!(r.path, Path::new(r"D:\a=b"));
        assert_eq!(r.within, SignedDuration::from_hours(36));
        for bad in [
            "x",
            "x=",
            "=2d",
            "x=0d",
            "x=2",
            "x=2y",
            "x=-1d",
            "x=2\u{e9}",
        ] {
            assert!(bad.parse::<Rule>().is_err(), "{bad}");
        }
    }

    #[test]
    fn recent_old_empty_and_shrunken() {
        let old = [
            ("b/1.gz", "2026-12-16T02:00:00Z", 35_000_000),
            ("b/2.gz", "2026-12-17T02:00:00Z", 36_000_000),
            ("b/3.gz", "2026-12-18T02:00:00Z", 36_500_000),
        ];
        let with = |t, n| {
            let mut v = old.to_vec();
            v.push(("b/4.gz", t, n));
            dumps(&v)
        };
        assert_eq!(with("2026-12-20T02:00:00Z", 37_000_000).status, Status::Ok);
        let tiny = with("2026-12-20T02:00:00Z", 20);
        assert_eq!(tiny.status, Status::Failing);
        assert!(tiny.reasons[0].contains("only 20 bytes") && tiny.reasons[0].contains("36.0 MB"));
        assert_eq!(with("2026-12-20T02:00:00Z", 0).status, Status::Failing);
        let late = dumps(&old);
        assert_eq!(late.status, Status::Late);
        assert!(
            late.reasons[0].contains("every 2 days"),
            "{:?}",
            late.reasons
        );
        assert_eq!(dumps(&[]).status, Status::Broken);
        // a file from the future does not make the old ones recent
        let future = with("2031-01-01T00:00:00Z", 1);
        assert_eq!(future.status, Status::Late, "{:?}", future.reasons);
        let only = dumps(&[("b/9.gz", "2031-01-01T00:00:00Z", 1)]);
        assert_eq!(only.status, Status::Unknown);
    }

    #[test]
    fn a_small_file_of_another_kind_is_not_a_shrunken_one() {
        let job = dumps(&[
            ("b/1.gz", "2026-12-18T02:00:00Z", 35_000_000),
            ("b/2.gz", "2026-12-19T02:00:00Z", 36_000_000),
            ("b/3.gz", "2026-12-20T02:00:00Z", 36_500_000),
            ("b/3.sha256", "2026-12-20T02:00:01Z", 64),
        ]);
        assert_eq!(job.status, Status::Ok);
    }

    #[test]
    fn a_real_folder() {
        let d = std::env::temp_dir().join(format!("overdue-fresh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let rule = Rule {
            path: d.clone(),
            within: SignedDuration::from_hours(1),
        };
        let now = Timestamp::now();
        assert_eq!(check(&rule, now).unwrap().status, Status::Broken);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("sub/a.txt"), "x").unwrap();
        assert_eq!(check(&rule, now).unwrap().status, Status::Ok);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
