//! Read-only, print-only and check-only command form recognition.
//!
//! Recognition here never grants permission: policy still decides every
//! command. It only tells shell analysis that a verified invocation leaves the
//! filesystem unchanged, preserving path evidence for later operations.

fn split_long(word: &str) -> (&str, Option<&str>) {
    word.split_once('=')
        .map_or((word, None), |(name, value)| (name, Some(value)))
}

fn attached_or_next<'a>(
    attached: &'a str,
    words: &mut impl Iterator<Item = &'a str>,
) -> Option<&'a str> {
    if attached.is_empty() {
        words.next()
    } else {
        Some(attached)
    }
}

fn all_tokens(value: &str, valid: impl Fn(&str) -> bool) -> bool {
    let mut any = false;
    for token in value.split(|ch: char| ch == ',' || ch.is_ascii_whitespace()) {
        if token.is_empty() {
            continue;
        }
        if !valid(token) {
            return false;
        }
        any = true;
    }
    any
}

/// Whether `date` only prints or formats time without setting the system clock
/// or touching files.
pub(super) fn date(arguments: &[String]) -> bool {
    let mut words = arguments.iter().map(String::as_str);
    let mut options = true;
    let mut saw_format = false;
    while let Some(word) = words.next() {
        if options && word == "--" {
            options = false;
            continue;
        }
        if options && word.starts_with('-') && word.len() > 1 {
            if let Some(long) = word.strip_prefix("--") {
                let (name, attached) = split_long(long);
                match name {
                    "utc" | "universal" | "rfc-email" | "rfc-2822" | "rfc-822" | "debug"
                    | "resolution" | "help" | "version"
                        if attached.is_none() => {}
                    "iso-8601" => {}
                    "date" | "reference" | "rfc-3339" => {
                        let value = attached.or_else(|| words.next());
                        if value.is_none_or(|value| value.is_empty() || value == "--") {
                            return false;
                        }
                    }
                    _ => return false,
                }
            } else {
                let mut chars = word[1..].chars();
                while let Some(flag) = chars.next() {
                    match flag {
                        'u' | 'R' | 'j' | 'n' => {}
                        'I' => {
                            // Optional attached format (`-I`, `-Is`, `-Iseconds`);
                            // does not consume a separate word.
                            break;
                        }
                        'd' | 'r' | 'v' | 'z' => {
                            let value = attached_or_next(chars.as_str(), &mut words);
                            if value.is_none_or(|value| value.is_empty() || value == "--") {
                                return false;
                            }
                            break;
                        }
                        _ => return false,
                    }
                }
            }
        } else if word.starts_with('+') && !saw_format {
            saw_format = true;
        } else {
            // A positional operand without leading `+` sets the system clock on
            // POSIX/BSD `date`.
            return false;
        }
    }
    true
}

/// Whether `hostname` only prints host/domain/address information without
/// changing the hostname or reading a setter file.
pub(super) fn hostname(arguments: &[String]) -> bool {
    for word in arguments {
        if !word.starts_with('-') || word.len() <= 1 || word == "--" {
            return false;
        }
        if let Some(long) = word.strip_prefix("--") {
            if !matches!(
                long,
                "short"
                    | "fqdn"
                    | "long"
                    | "domain"
                    | "ip-address"
                    | "all-ip-addresses"
                    | "alias"
                    | "all-fqdns"
                    | "yp"
                    | "nis"
                    | "version"
                    | "help"
            ) {
                return false;
            }
        } else if !word[1..].bytes().all(|flag| b"sfdiIaAyVh".contains(&flag)) {
            return false;
        }
    }
    true
}

/// Metadata-only `ps` output fields that exclude full command lines and
/// environments.
const PS_METADATA_FIELDS: &[&str] = &[
    "pid", "ppid", "pgid", "pgrp", "sid", "sess", "tpgid", "uid", "euid", "ruid", "svuid", "gid",
    "egid", "rgid", "svgid", "user", "euser", "ruser", "group", "egroup", "rgroup", "stat",
    "state", "s", "pcpu", "%cpu", "pmem", "%mem", "cpu", "c", "psr", "pri", "nice", "ni", "rss",
    "vsz", "vsize", "sz", "time", "cputime", "etime", "etimes", "lstart", "start", "started",
    "tty", "tt", "tname", "comm", "ucomm", "wq", "thcount", "nlwp", "wchan", "flags", "f",
    "acflag", "majflt", "minflt", "utime", "stime",
];

fn valid_ps_pidlist(value: &str) -> bool {
    all_tokens(value, |token| {
        token.bytes().all(|byte| byte.is_ascii_digit())
    })
}

fn valid_ps_fields(value: &str) -> bool {
    all_tokens(value, |token| {
        let field = token.split_once('=').map_or(token, |(name, _)| name);
        PS_METADATA_FIELDS.contains(&field.to_ascii_lowercase().as_str())
    })
}

/// Whether `ps` selects processes and prints only verified metadata fields
/// (requiring explicit `-o`/`--format` without command lines, environments or
/// unknown flags).
pub(super) fn ps(arguments: &[String]) -> bool {
    if arguments.is_empty() {
        return false;
    }
    let mut words = arguments.iter().map(String::as_str);
    let mut saw_format = false;
    while let Some(word) = words.next() {
        if !word.starts_with('-') || word.len() <= 1 || word == "--" {
            return false;
        }
        if let Some(long) = word.strip_prefix("--") {
            let (name, attached) = split_long(long);
            match name {
                "no-headers" | "headers" | "forest" if attached.is_none() => {}
                "pid" | "ppid" => {
                    if !attached
                        .or_else(|| words.next())
                        .is_some_and(valid_ps_pidlist)
                    {
                        return false;
                    }
                }
                "format" => {
                    if !attached
                        .or_else(|| words.next())
                        .is_some_and(valid_ps_fields)
                    {
                        return false;
                    }
                    saw_format = true;
                }
                _ => return false,
            }
        } else {
            let mut chars = word[1..].chars();
            while let Some(flag) = chars.next() {
                match flag {
                    'A' | 'e' | 'a' | 'x' | 'r' | 'c' | 'H' | 'T' => {}
                    'p' => {
                        if !attached_or_next(chars.as_str(), &mut words)
                            .is_some_and(valid_ps_pidlist)
                        {
                            return false;
                        }
                        break;
                    }
                    'o' => {
                        if !attached_or_next(chars.as_str(), &mut words)
                            .is_some_and(valid_ps_fields)
                        {
                            return false;
                        }
                        saw_format = true;
                        break;
                    }
                    _ => return false,
                }
            }
        }
    }
    saw_format
}

/// Whether `rustfmt` runs strictly in check-only mode (`--check`, with no
/// write-capable `--emit`, `--backup`, `--print-config` or unknown options).
pub(super) fn rustfmt(executable: &str, arguments: &[String]) -> bool {
    if !super::installed_tool(executable, "rustfmt", ".cargo/bin/rustfmt") {
        return false;
    }
    let mut words = arguments.iter().map(String::as_str);
    let mut options = true;
    let mut saw_check = false;
    while let Some(word) = words.next() {
        if options && word == "--" {
            options = false;
            continue;
        }
        if options && word.starts_with('-') && word != "-" {
            if let Some(long) = word.strip_prefix("--") {
                let (name, attached) = split_long(long);
                match name {
                    "check" if attached.is_none() => saw_check = true,
                    "files-with-diff" | "verbose" | "quiet" | "unstable-features"
                    | "skip-children"
                        if attached.is_none() => {}
                    "edition" | "style-edition" | "config-path" | "color" => {
                        let value = attached.or_else(|| words.next());
                        if value.is_none_or(|value| value.is_empty() || value == "--") {
                            return false;
                        }
                    }
                    "config" => {
                        let value = attached.or_else(|| words.next());
                        let Some(value) = value.filter(|value| !value.is_empty() && *value != "--")
                        else {
                            return false;
                        };
                        // Reject inline config overrides that could re-enable file writes.
                        if value.split(',').any(|entry| {
                            let key = entry.split_once('=').map_or(entry, |(key, _)| key).trim();
                            key.eq_ignore_ascii_case("emit_mode")
                                || key.eq_ignore_ascii_case("backup")
                        }) {
                            return false;
                        }
                    }
                    _ => return false,
                }
            } else if word.len() > 1 && word[1..].bytes().all(|flag| b"lvq".contains(&flag)) {
                // Short check-safe flags: -l (--files-with-diff), -v, -q.
            } else {
                return false;
            }
        }
    }
    saw_check
}

#[cfg(test)]
mod tests {
    use super::{date, hostname, ps, rustfmt};

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_owned()).collect()
    }

    #[test]
    fn date_accepts_print_forms_and_rejects_time_setting() {
        for allowed in [
            &[][..],
            &["-u"],
            &["--utc"],
            &["+%Y-%m-%dT%H:%M:%SZ"],
            &["-u", "+%s"],
            &["-Iseconds"],
            &["--iso-8601=seconds"],
            &["-uR"],
            &["-r", "1700000000"],
            &["-d", "2026-01-01", "+%F"],
            &["--date=2026-01-01", "--", "+%F"],
        ] {
            assert!(date(&args(allowed)), "{allowed:?}");
        }
        for rejected in [
            &["12312359"][..],
            &["-u", "12312359"],
            &["-s", "2026-01-01"],
            &["--set=2026-01-01"],
            &["-us", "2026-01-01"],
            &["-f", "%Y", "2026"],
            &["-d"],
            &["--unknown"],
            &["+%F", "+%T"],
        ] {
            assert!(!date(&args(rejected)), "{rejected:?}");
        }
    }

    #[test]
    fn hostname_accepts_print_flags_and_rejects_setters() {
        for allowed in [&[][..], &["-s"], &["-f"], &["--fqdn"], &["-I"], &["-sf"]] {
            assert!(hostname(&args(allowed)), "{allowed:?}");
        }
        for rejected in [
            &["acme-host"][..],
            &["-F", "/tmp/host"],
            &["--file=/tmp/host"],
            &["--boot"],
            &["--"],
            &["--unknown"],
        ] {
            assert!(!hostname(&args(rejected)), "{rejected:?}");
        }
    }

    #[test]
    fn ps_accepts_verified_metadata_forms_and_rejects_command_lines_or_environments() {
        for allowed in [
            &["-p", "1234", "-o", "pid,etime,pcpu,comm"][..],
            &["-p", "1234,5678", "-o", "pid=,ppid=,stat=,comm="],
            &["-Ao", "pid,ppid,stat,comm"],
            &["-eo", "pid,etime,comm"],
            &["--pid=1234", "--format=pid,rss,comm", "--no-headers"],
        ] {
            assert!(ps(&args(allowed)), "{allowed:?}");
        }
        for rejected in [
            &[][..],
            &["aux"],
            &["e"],
            &["-ef"],
            &["-A"],
            &["-p", "1234"],
            &["-p", "1234", "-o", "pid,args"],
            &["-p", "1234", "-o", "pid,command"],
            &["-p", "1234", "-o", "pid,cmd"],
            &["-E", "-p", "1234", "-o", "pid,comm"],
            &["-p", "1234", "-O", "pid"],
            &["-p", "1234", "--unknown", "-o", "pid,comm"],
            &["-p", "abc", "-o", "pid,comm"],
            &["-p", "1234", "-o", "pid,comm", "extra"],
        ] {
            assert!(!ps(&args(rejected)), "{rejected:?}");
        }
    }

    #[test]
    fn rustfmt_accepts_check_mode_and_rejects_writes_or_unknown_flags() {
        for allowed in [
            &["--check", "src/main.rs"][..],
            &[
                "--edition",
                "2024",
                "--config",
                "skip_children=true",
                "--check",
                "src/lib.rs",
            ],
            &["--edition=2024", "--check", "-l", "--", "src/main.rs"],
            &["--check", "--color=never", "-q", "src/a.rs", "src/b.rs"],
        ] {
            assert!(rustfmt("rustfmt", &args(allowed)), "{allowed:?}");
            assert!(rustfmt("/usr/local/bin/rustfmt", &args(allowed)));
        }
        for rejected in [
            &["src/main.rs"][..],
            &[
                "--edition",
                "2024",
                "--config",
                "skip_children=true",
                "src/main.rs",
            ],
            &["--check", "--emit=files", "src/main.rs"],
            &["--check", "--emit", "stdout", "src/main.rs"],
            &["--check", "--backup", "src/main.rs"],
            &["--check", "--config", "emit_mode=Files", "src/main.rs"],
            &[
                "--check",
                "--config=skip_children=true,emit_mode=Files",
                "src/main.rs",
            ],
            &["--check", "--config", "backup=true", "src/main.rs"],
            &["--check", "--print-config", "default", "out.toml"],
            &["--", "--check", "src/main.rs"],
            &["--check", "--unknown", "src/main.rs"],
            &["--check", "--edition"],
        ] {
            assert!(!rustfmt("rustfmt", &args(rejected)), "{rejected:?}");
        }
        assert!(!rustfmt("./rustfmt", &args(&["--check", "src/main.rs"])));
    }
}
