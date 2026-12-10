//! Is the program or script a job runs still there?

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

/// Splits a command line into words, honouring double and single quotes.
pub fn words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    for c in line.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.push(c),
            None if c == '"' || c == '\'' => quote = Some(c),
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

/// The script an interpreter is told to run, when it is named by its full path.
///
/// Only the first argument that is not an option counts. A later one may well be
/// a file the job is about to write, which need not exist yet.
pub fn script_in<'a>(program: &str, arguments: &'a [String]) -> Option<&'a str> {
    const INTERPRETERS: [&str; 15] = [
        "powershell",
        "pwsh",
        "cmd",
        "wscript",
        "cscript",
        "python",
        "python3",
        "pythonw",
        "py",
        "node",
        "perl",
        "ruby",
        "sh",
        "bash",
        "dash",
    ];
    const SCRIPTS: [&str; 8] = ["ps1", "py", "bat", "cmd", "vbs", "js", "sh", "pl"];
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let name = name.to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    if !INTERPRETERS.contains(&name) {
        return None;
    }
    let path = arguments
        .iter()
        .map(String::as_str)
        // `-x` and `/c` are options. `/home/a/x.sh` is not.
        .find(|a| !a.starts_with('-') && !(a.starts_with('/') && a.len() <= 3))?;
    let extension = Path::new(path).extension()?.to_str()?;
    SCRIPTS
        .iter()
        .any(|s| extension.eq_ignore_ascii_case(s))
        .then_some(path)
}
