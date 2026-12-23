//! Will the shell be able to start what stands in a crontab line?
//!
//! Only the first real command is looked at, and only what is certain is said: a wrong
//! "it is broken" would be worse than saying nothing.

use crate::files;

#[derive(Debug, Default)]
struct Word {
    text: String,
    /// It holds something only the shell can fill in, such as `$HOME` or `*`.
    open: bool,
}

/// One command of the line, and what joins it to the next: `&&`, `;` and so on.
#[derive(Debug, Default)]
struct Step {
    words: Vec<Word>,
    then: &'static str,
}

/// What the shell is given: cron cuts the line at the first `%` that has no `\` before it.
/// The rest is the command's input.
pub fn before_percent(command: &str) -> (String, bool) {
    let mut out = String::new();
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'%') => {
                chars.next();
                out.push('%');
            }
            '%' => return (out, true),
            c => out.push(c),
        }
    }
    (out, false)
}

/// Whether a quote or bracket is still open at the end. The shell then runs nothing at all.
fn unfinished(command: &str) -> bool {
    // `$'...'` has rules of its own
    if command.contains("$'") {
        return false;
    }
    let mut open: Vec<char> = Vec::new();
    let mut before = ' ';
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match (open.last(), c) {
            (Some('\''), '\'') | (Some('"'), '"') | (Some('`'), '`') | (Some(')'), ')') => {
                open.pop();
            }
            (Some('\''), _) => {}
            (_, '\\') => {
                chars.next();
            }
            (_, '$') if chars.peek() == Some(&'(') => {
                chars.next();
                open.push(')');
            }
            (_, '`') => open.push('`'),
            (Some('"'), _) => {}
            (_, '\'' | '"') => open.push(c),
            (_, '(') => open.push(')'),
            (_, '#') if before.is_whitespace() => break,
            _ => {}
        }
        before = c;
    }
    !open.is_empty()
}

/// Splits a line into its commands, up to the first thing that would need a real shell.
fn steps(line: &str) -> Vec<Step> {
    let mut steps = vec![Step::default()];
    let mut word: Option<Word> = None;
    let mut quote = None;
    // the next word names a file for `>` or `<`
    let mut redirect = false;
    let mut chars = line.chars().peekable();

    fn finish(steps: &mut [Step], word: &mut Option<Word>, redirect: &mut bool) {
        if let Some(word) = word.take()
            && !std::mem::take(redirect)
            && let Some(step) = steps.last_mut()
        {
            step.words.push(word);
        }
    }

    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            let word = word.get_or_insert_default();
            match c {
                c if c == q => quote = None,
                '\\' if q == '"' => word.text.extend(chars.next()),
                '$' | '`' if q == '"' => {
                    word.open = true;
                    word.text.push(c);
                }
                c => word.text.push(c),
            }
            continue;
        }
        match c {
            '\'' | '"' => {
                word.get_or_insert_default();
                quote = Some(c);
            }
            '\\' => word.get_or_insert_default().text.extend(chars.next()),
            '#' if word.is_none() => break,
            '(' | ')' | '`' => {
                word.get_or_insert_default().open = true;
                break;
            }
            '$' if chars.peek() == Some(&'(') => {
                word.get_or_insert_default().open = true;
                break;
            }
            '>' | '<' => {
                // the 2 of `2>` is no word
                if word
                    .as_ref()
                    .is_some_and(|w| w.text.bytes().all(|b| b.is_ascii_digit()))
                {
                    word = None;
                }
                finish(&mut steps, &mut word, &mut redirect);
                while chars
                    .next_if(|c| matches!(c, '>' | '<' | '&' | '|'))
                    .is_some()
                {}
                redirect = true;
            }
            '&' if chars.peek() == Some(&'>') => {}
            '&' | '|' | ';' | '\n' => {
                finish(&mut steps, &mut word, &mut redirect);
                redirect = false;
                let twice = chars.next_if_eq(&c).is_some();
                if let Some(step) = steps.last_mut() {
                    step.then = match (c, twice) {
                        ('&', true) => "&&",
                        ('|', true) => "||",
                        ('&', _) => "&",
                        ('|', _) => "|",
                        _ => ";",
                    };
                }
                steps.push(Step::default());
            }
            c if c.is_whitespace() => finish(&mut steps, &mut word, &mut redirect),
            c => {
                let word = word.get_or_insert_default();
                word.open |=
                    matches!(c, '$' | '*' | '?' | '[' | '{') || (c == '~' && word.text.is_empty());
                word.text.push(c);
            }
        }
    }
    finish(&mut steps, &mut word, &mut redirect);
    steps
}

/// `NAME=value` before a command.
fn assignment(word: &str) -> Option<&str> {
    let (name, _) = word.split_once('=')?;
    let ok = !name.starts_with(|c: char| c.is_ascii_digit())
        && !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    ok.then_some(name)
}

/// Programs that start another one, with those of their options that take a value.
const STARTERS: [(&str, &str); 9] = [
    ("nice", "n"),
    ("ionice", "cn"),
    ("timeout", "ks"),
    ("nohup", ""),
    ("chronic", ""),
    ("setsid", ""),
    ("exec", "a"),
    ("env", "uC"),
    ("sudo", "ugpCDRThr"),
];

/// What the shell knows itself. Nothing is said about lines that begin with these.
const BUILTIN: &str = " . : [ [[ ! { alias bg break builtin case command compgen continue \
declare dirs disown echo enable eval exit false fc fg for function getopts hash help history if \
jobs kill let local logout mapfile popd printf pushd pwd read readonly return select set shift \
shopt source suspend test time times trap true type typeset ulimit umask unalias unset until \
wait while ";

/// Why a crontab line cannot do its work, if that is certain. `path` is where cron looks for
/// programs given by name only, when that is known.
pub fn problem(command: &str, path: Option<&str>) -> Option<String> {
    let (line, cut) = before_percent(command);
    if unfinished(&line) || (cut && line.ends_with('+')) {
        return Some(if cut {
            format!(
                "cron ends a command at the first %, so the shell gets only: {} (write \\% instead)",
                line.trim_end()
            )
        } else {
            "a quote or bracket in it is never closed, so the shell runs nothing".into()
        });
    }
    let mut path = path;
    let mut folder: Option<String> = None;
    for step in steps(&line) {
        let mut words = step.words.as_slice();
        while let [first, rest @ ..] = words
            && let Some(name) = assignment(&first.text)
        {
            if name == "PATH" {
                path = None;
            }
            words = rest;
        }
        let [program, arguments @ ..] = words else {
            // only assignments, or nothing
            if step.then == ";" || step.then == "&&" {
                continue;
            }
            return None;
        };
        if program.open {
            return None;
        }
        match program.text.as_str() {
            "cd" => {
                let to = arguments.first().filter(|w| !w.open)?;
                if step.then == "&&" && files::is_missing(&to.text) {
                    return Some(files::gone("folder", &to.text));
                }
                folder = Some(to.text.clone()).filter(|d| d.starts_with('/'));
            }
            "export" => {
                if arguments.iter().any(|w| w.text.starts_with("PATH")) {
                    path = None;
                }
            }
            "set" | "umask" | "ulimit" => {}
            "." | "source" => {
                let file = arguments.first().filter(|w| !w.open)?;
                if files::is_missing(&file.text) {
                    return Some(files::gone("script", &file.text));
                }
                // it may change anything
                return None;
            }
            _ => return program_problem(program, arguments, folder.as_deref(), path),
        }
        if step.then != ";" && step.then != "&&" {
            return None;
        }
    }
    None
}

fn program_problem(
    program: &Word,
    arguments: &[Word],
    folder: Option<&str>,
    path: Option<&str>,
) -> Option<String> {
    let name = program.text.as_str();
    if BUILTIN.split(' ').any(|b| b == name) {
        return None;
    }
    if name.contains('/') {
        let file = match folder {
            _ if name.starts_with('/') => name.to_string(),
            Some(folder) => format!("{folder}/{}", name.trim_start_matches("./")),
            None => return None,
        };
        if files::is_missing(&file) {
            return Some(files::gone("program", &file));
        }
        if let Some(why) = files::cannot_start(&file, path) {
            return Some(why);
        }
    } else if name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
        && let Some(why) = path.and_then(|p| files::not_in(p, name))
    {
        return Some(why);
    }

    let base = name.rsplit('/').next().unwrap_or(name);
    if base == "overdue" && arguments.first().is_some_and(|w| w.text == "run") {
        let at = arguments.iter().position(|w| w.text == "--")?;
        let [program, arguments @ ..] = &arguments[at + 1..] else {
            return None;
        };
        if program.open {
            return None;
        }
        // no shell stands between, so there are no builtins either
        return program_problem(program, arguments, folder, path);
    }
    if let Some((_, valued)) = STARTERS.iter().find(|(n, _)| *n == base) {
        // sudo looks for programs in places of its own
        let mut path = path.filter(|_| base != "sudo");
        let mut rest = arguments;
        while let [first, more @ ..] = rest {
            let text = first.text.as_str();
            if base == "env" && assignment(text).is_some() {
                if text.starts_with("PATH=") {
                    path = None;
                }
                rest = more;
            } else if let Some(option) = text.strip_prefix('-') {
                // `env -S "a b"` is a line of its own; `sudo -i` and `-s` start a shell
                if (base == "env" && option.starts_with('S'))
                    || (base == "sudo" && matches!(option, "i" | "s" | "e" | "l" | "v"))
                {
                    return None;
                }
                let takes_next = option.len() == 1 && valued.contains(option);
                rest = if takes_next { more.get(1..)? } else { more };
            } else {
                break;
            }
        }
        if base == "timeout" {
            rest = rest.get(1..)?;
        }
        let [program, arguments @ ..] = rest else {
            return None;
        };
        if program.open {
            return None;
        }
        return program_problem(program, arguments, folder, path);
    }

    // Everything up to the first thing the shell fills in is certain.
    let known: Vec<String> = arguments
        .iter()
        .take_while(|w| !w.open)
        .map(|w| w.text.clone())
        .collect();
    let script = files::script_in(name, &known)?;
    let script = match folder {
        Some(folder) if !script.starts_with('/') => format!("{folder}/{script}"),
        _ => script,
    };
    files::is_missing(&script).then(|| files::gone("script", &script))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_signs_that_cut_a_command_in_two() {
        // these five were run by the real cron: the first three did nothing at all
        for broken in [
            "(date +%F) > /tmp/a",
            "echo a > /tmp/x-$(date +%F)",
            "date +%F > /tmp/a",
            "tar czf \"/b/$(date +%F).tgz\" /home",
            "echo `date +%F`",
        ] {
            let why = problem(broken, None).expect(broken);
            assert!(why.contains("first %"), "{why}");
        }
        for fine in [
            "cat > /tmp/a%hello%world",
            "echo x-$(date +\\%F)",
            "mail -s 'it is done' me%text",
        ] {
            assert_eq!(problem(fine, None), None, "{fine}");
        }
        assert_eq!(before_percent("a \\% b % c"), ("a % b ".into(), true));
    }

    #[test]
    fn quotes_that_stay_open() {
        assert!(problem("echo 'a", None).unwrap().contains("never closed"));
        assert!(problem("(cd /; ls", None).is_some());
        for fine in [
            "echo \"it's $(echo ')') \" '(' \\( ",
            "echo hi # don't",
            "case a in a) echo b;; esac",
            "echo a#'b'",
            "echo $'it\\'s'",
        ] {
            assert!(!unfinished(fine), "{fine}");
        }
    }

    fn texts(line: &str) -> Vec<(Vec<String>, &'static str)> {
        steps(line)
            .into_iter()
            .map(|s| (s.words.into_iter().map(|w| w.text).collect(), s.then))
            .collect()
    }

    #[test]
    fn a_line_is_split_as_the_shell_does() {
        let v = |w: &[&str]| w.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        assert_eq!(
            texts(r#"cd "/a b" && ./x\ y 'c;d' >/dev/null 2>&1; z | w &> log"#),
            [
                (v(&["cd", "/a b"]), "&&"),
                (v(&["./x y", "c;d"]), ";"),
                (v(&["z"]), "|"),
                (v(&["w"]), "")
            ]
        );
        // what follows a `$(` is not split any more
        assert_eq!(texts("a b$(c; d)"), [(v(&["a", "b"]), "")]);
        assert_eq!(texts("a x2>f # b"), [(v(&["a", "x2"]), "")]);
    }

    #[cfg(unix)]
    mod with_files {
        use super::super::*;
        use std::os::unix::fs::PermissionsExt;

        #[test]
        fn what_the_shell_would_not_find_or_start() {
            let d = std::env::temp_dir().join(format!("overdue-command-{}", std::process::id()));
            std::fs::create_dir_all(d.join("my dir")).unwrap();
            let make = |name: &str, text: &str, mode| {
                std::fs::write(d.join(name), text).unwrap();
                std::fs::set_permissions(d.join(name), PermissionsExt::from_mode(mode)).unwrap();
            };
            make("ok.sh", "#!/bin/sh\n", 0o755);
            make("my dir/ok.sh", "#!/bin/sh\n", 0o755);
            make("noexec.sh", "#!/bin/sh\n", 0o644);
            make("crlf.sh", "#!/bin/sh\r\n", 0o755);
            make("asks.py", "#!/no/such/python\n", 0o755);
            make("env.py", "#!/usr/bin/env overdue-lang\n", 0o755);
            let at = d.to_str().unwrap();
            let path = Some("/usr/bin:/bin");

            for (line, want) in [
                ("D/noexec.sh", "not executable"),
                ("D/crlf.sh", "Windows line breaks"),
                ("D/asks.py", "/no/such/python, which is not there"),
                ("D/env.py", "there is no overdue-lang"),
                ("D/gone.sh --all", "program is gone"),
                ("D/gone.sh || echo failed", "program is gone"),
                ("D/gone.sh > /tmp/x-$(date)", "program is gone"),
                ("FOO=1 D/gone.sh", "program is gone"),
                ("D", "a folder"),
                ("cd D/none && ./x", "folder is gone"),
                ("cd D && ./gone.sh", "/gone.sh"),
                ("cd D; sh none.sh", "script is gone"),
                ("nice -n 19 D/gone.sh", "program is gone"),
                ("nice -n19 ionice -c 3 D/gone.sh", "program is gone"),
                ("timeout -k 5 1h D/gone.sh", "program is gone"),
                ("/usr/bin/env A=b sh D/gone.sh", "script is gone"),
                ("sh D/gone.sh >/dev/null 2>&1", "script is gone"),
                (". D/gone.sh; x", "script is gone"),
                ("no-such-overdue-program -x", "there is no no-such-overdue"),
            ] {
                let line = line.replace('D', at);
                let why = problem(&line, path).unwrap_or_else(|| panic!("{line}"));
                assert!(why.contains(want), "{line}: {why}");
            }
            for fine in [
                "D/ok.sh",
                "'D/my dir/ok.sh'",
                "D/my\\ dir/ok.sh --out D/new.sh",
                "sh D/noexec.sh",
                "cd D && ./ok.sh",
                "cd D/none; true",
                "test -x D/gone.sh && D/gone.sh",
                "[ -x D/gone.sh ] && D/gone.sh",
                "command -v x >/dev/null && x",
                "FOO=$(cat D/none) no-such",
                "$HOME/x",
                "PATH=/opt/x:$PATH no-such",
                "export PATH=/opt/x; no-such",
                "for i in 1 2; do no-such; done",
                "sh -c 'no-such'",
                "ls",
                "",
            ] {
                let line = fine.replace('D', at);
                assert_eq!(problem(&line, path), None, "{line}");
            }
            // a PATH nobody told us about is not judged
            assert_eq!(problem("no-such", None), None);
            let literal = problem("ls", Some("/no/bin:$PATH")).unwrap();
            assert!(literal.contains("as it is written"), "{literal}");
            std::fs::remove_dir_all(&d).unwrap();
        }
    }
}
