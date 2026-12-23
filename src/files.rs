//! Is the program or script a job runs still there, and can it start?

use std::path::Path;

/// True only when the path is certainly missing.
///
/// Relative names, network paths and paths we may not look at are left alone:
/// a guess there would be a false alarm, and touching a network share can send
/// your login to whoever runs it.
pub fn is_missing(path: &str) -> bool {
    if path.starts_with(r"\\") || path.starts_with("//") {
        return false;
    }
    let path = Path::new(path);
    path.is_absolute() && matches!(path.try_exists(), Ok(false))
}

/// "the program is gone: C:\x.exe", or that its whole drive is away, such as
/// a USB disk or a network drive.
pub fn gone(what: &str, path: &str) -> String {
    let on_drive = path.as_bytes().get(1..3) == Some(b":\\");
    match path.get(..3).filter(|_| on_drive) {
        Some(root) if cfg!(windows) && is_missing(root) => format!(
            "its {what} is on drive {}, which is not there now: {path}",
            &root[..2]
        ),
        _ => format!("the {what} is gone: {path}"),
    }
}

/// Splits a Windows command line, where only double quotes keep words together.
pub fn windows_words(line: &str) -> Vec<String> {
    split(line, &['"'])
}

/// Splits a command line as systemd and PowerShell do, with both kinds of quotes.
pub fn words(line: &str) -> Vec<String> {
    split(line, &['"', '\''])
}

fn split(line: &str, quotes: &[char]) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    for c in line.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.push(c),
            None if quotes.contains(&c) => quote = Some(c),
            None if c.is_whitespace() => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            None => word.push(c),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// The name of a program without its folder, `.exe` and version: `python3.13` is `python`.
fn base(program: &str) -> String {
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let name = name.to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.')
        .to_string()
}

/// The script an interpreter is told to run.
///
/// Only the first argument that is not an option counts. A later one may well be
/// a file the job is about to write, which need not exist yet.
pub fn script_in(program: &str, arguments: &[String]) -> Option<String> {
    const INTERPRETERS: [&str; 14] = [
        "cmd", "wscript", "cscript", "python", "pythonw", "py", "node", "perl", "ruby", "php",
        "sh", "bash", "dash", "zsh",
    ];
    const SCRIPTS: [&str; 10] = [
        "ps1", "py", "bat", "cmd", "vbs", "js", "sh", "pl", "php", "rb",
    ];
    let name = base(program);
    let path = if matches!(name.as_str(), "powershell" | "pwsh") {
        powershell_script(arguments)?
    } else if INTERPRETERS.contains(&name.as_str()) {
        let option = |a: &str| {
            // `-x`, `/c` and `//B` are options. `/home/a/x.sh` is not.
            a.starts_with('-') || a.starts_with("//") || (a.starts_with('/') && a.len() <= 3)
        };
        arguments.iter().find(|a| !option(a))?.clone()
    } else {
        return None;
    };
    let extension = Path::new(&path).extension()?.to_str()?;
    SCRIPTS
        .iter()
        .any(|s| extension.eq_ignore_ascii_case(s))
        .then_some(path)
}

/// PowerShell takes options with values, such as `-ExecutionPolicy Bypass`. A script is
/// certain after `-File`, at the start of `-Command`, or as the very first word.
fn powershell_script(arguments: &[String]) -> Option<String> {
    let first = arguments.first()?;
    if !first.starts_with(['-', '/', '&']) {
        return Some(first.clone());
    }
    for (at, argument) in arguments.iter().enumerate() {
        let option = argument.to_ascii_lowercase();
        if option.len() < 2 || !option.starts_with('-') {
            continue;
        }
        if "-file".starts_with(&option) {
            return arguments.get(at + 1).cloned();
        }
        if "-command".starts_with(&option) {
            // `& 'C:\my jobs\x.ps1' -All`, as one quoted word or as several
            let command = arguments[at + 1..].join(" ");
            let command = command.trim_start().trim_start_matches(['&', '.']);
            return words(command).into_iter().next();
        }
    }
    None
}

/// Why Linux will refuse to start this file, if that is certain. `path` is where a program
/// given by name only is looked for, when that is known.
#[cfg(unix)]
pub fn cannot_start(file: &str, path: Option<&str>) -> Option<String> {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    let meta = std::fs::metadata(file).ok()?;
    if meta.is_dir() {
        return Some(format!("it is told to run a folder: {file}"));
    }
    if meta.is_file() && meta.permissions().mode() & 0o111 == 0 {
        return Some(format!("the program is not executable (chmod +x {file})"));
    }
    if !meta.is_file() {
        return None;
    }
    let mut head = Vec::new();
    let open = std::fs::File::open(file).ok()?;
    open.take(256).read_to_end(&mut head).ok()?;
    first_line(&head, file, path)
}

#[cfg(not(unix))]
pub fn cannot_start(_: &str, _: Option<&str>) -> Option<String> {
    None
}

/// Judges the `#!` line of a script.
#[cfg(unix)]
fn first_line(head: &[u8], file: &str, path: Option<&str>) -> Option<String> {
    let line = head.strip_prefix(b"#!")?;
    // Without a line break the line is longer than what was read.
    let line = &line[..line.iter().position(|b| *b == b'\n')?];
    let line = std::str::from_utf8(line).ok()?;
    let mut words = line.trim_end_matches('\r').split_whitespace();
    let interpreter = words.next()?;
    let name = words.next();
    let through_env = interpreter.ends_with("/env");
    if line.ends_with('\r') && (name.is_none() || through_env) {
        return Some(format!(
            "it has Windows line breaks, so Linux cannot find what its first line asks for (sed -i 's/\\r$//' {file})"
        ));
    }
    if is_missing(interpreter) {
        return Some(format!(
            "its first line asks for {interpreter}, which is not there: {file}"
        ));
    }
    let name = name.filter(|n| through_env && !n.starts_with('-') && !n.contains('='))?;
    not_in(path?, name).map(|why| format!("{why}; the first line of {file} asks for it"))
}

/// Why a program given by name only will not be found in `path`, if that is certain.
pub fn not_in(path: &str, name: &str) -> Option<String> {
    let mut unsure = false;
    let mut found = |dir: &str| {
        let there = Path::new(dir).join(name).try_exists();
        unsure |= there.is_err();
        matches!(there, Ok(true))
    };
    for dir in path.split(':') {
        // cron does not replace `$PATH` or `~`, so nothing is ever found there.
        if dir.contains('$') || dir.starts_with('~') {
            continue;
        }
        if !dir.starts_with('/') || found(dir) {
            return None;
        }
    }
    const USUAL: [&str; 7] = [
        "/usr/local/sbin",
        "/usr/local/bin",
        "/usr/sbin",
        "/usr/bin",
        "/sbin",
        "/bin",
        "/snap/bin",
    ];
    let elsewhere = USUAL.into_iter().find(|d| found(d));
    if unsure {
        return None;
    }
    let looks = if path.contains('$') {
        format!("cron takes PATH={path} as it is written, without replacing the variable")
    } else {
        format!("cron looks for programs only in {path}")
    };
    Some(match elsewhere {
        Some(dir) => format!("{looks}, so it does not find {name} (write {dir}/{name})"),
        None => format!("{looks}, and there is no {name}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn powershell_scripts_however_they_are_given() {
        for (line, want) in [
            (
                r"-ExecutionPolicy Bypass -File C:\a\x.ps1 -Out C:\new.js",
                Some(r"C:\a\x.ps1"),
            ),
            (
                r#"-NoProfile -Command "& 'C:\my jobs\x.ps1' -All""#,
                Some(r"C:\my jobs\x.ps1"),
            ),
            (r"-c . C:\a\x.ps1", Some(r"C:\a\x.ps1")),
            (r"C:\a\x.ps1", Some(r"C:\a\x.ps1")),
            (
                r#"-File "C:\Bob's jobs\x.ps1" -Who Bob's"#,
                Some(r"C:\Bob's jobs\x.ps1"),
            ),
            (r"-Command Get-Date | Out-File C:\a\x.js", None),
            (r"-ExecutionPolicy Bypass", None),
        ] {
            let got = script_in("powershell.exe", &windows_words(line));
            assert_eq!(got.as_deref(), want, "{line}");
        }
        let php = words("-q /var/www/a/cron.php --all");
        assert_eq!(
            script_in("/usr/bin/php8.4", &php).as_deref(),
            Some("/var/www/a/cron.php")
        );
    }

    #[cfg(unix)]
    #[test]
    fn first_lines_that_linux_cannot_use() {
        let judge = |head: &str| first_line(head.as_bytes(), "/x", None);
        assert!(
            judge("#!/bin/bash\r\necho")
                .unwrap()
                .contains("Windows line breaks")
        );
        assert!(
            judge("#!/usr/bin/env python3\r\n")
                .unwrap()
                .contains("Windows line breaks")
        );
        // an option with a line break is the interpreter's own problem
        for fine in ["#!/bin/sh -e\r\n", "\x7fELF", "echo hi\n", "#!/very/long"] {
            assert_eq!(judge(fine), None, "{fine}");
        }
    }
}
