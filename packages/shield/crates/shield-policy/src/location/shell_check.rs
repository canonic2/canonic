//! Recognizes fixed, single-file POSIX/Bash/Zsh syntax checks and script-file launches.
use std::path::Path;

/// Whether `path` names standard input rather than a filesystem script path.
pub(crate) fn stdin_path(path: &str) -> bool {
    matches!(path, "-" | "/dev/stdin" | "/dev/fd/0" | "/proc/self/fd/0")
}

/// Whether `name` is one of the POSIX/Bash/Zsh shells modeled here.
pub(crate) fn is_shell_name(name: &str) -> bool {
    matches!(name, "sh" | "bash" | "zsh")
}

fn system_shell_name(executable: &str) -> Option<&str> {
    if is_shell_name(executable) {
        return Some(executable);
    }
    let path = Path::new(executable);
    let parent = path.parent()?;
    if ![Path::new("/bin"), Path::new("/usr/bin")].contains(&parent) {
        return None;
    }
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| is_shell_name(name))
}

/// Whether `file` contains an explicit path separator rather than a bare name
/// that shells search `PATH` for when absent from the working directory.
fn has_path_separator(file: &str) -> bool {
    file.contains('/') || (cfg!(windows) && file.contains('\\'))
}

struct ShellScript<'a> {
    file: &'a str,
    noexec: bool,
    has_arguments: bool,
    no_rcs: bool,
}

/// Parsed script-file launch of `sh`, `bash` or `zsh`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScriptRun<'a> {
    pub(crate) file: &'a str,
    /// Whether `zsh` disabled startup files via `-f` or `--no-rcs`.
    pub(crate) no_rcs: bool,
}

fn parse_script<'a>(name: &str, arguments: &[&'a str]) -> Option<ShellScript<'a>> {
    let bash = name == "bash";
    let zsh = name == "zsh";
    let mut at = 0;
    let mut noexec = false;
    let mut no_rcs = false;
    if bash {
        while let Some(&option) = arguments.get(at) {
            match option {
                "--norc" | "--noprofile" | "--posix" | "--verbose" => at += 1,
                _ => break,
            }
        }
    }
    while let Some(&option) = arguments.get(at) {
        if option == "--" {
            at += 1;
            break;
        }
        if option == "-" || !option.starts_with(['-', '+']) {
            break;
        }
        // Reject `+` options so shell option parsing never disagrees with
        // Shield's argument grammar (which stops options at `+...`) and `+n`
        // cannot disable noexec.
        if option.starts_with('+') {
            return None;
        }
        if option.starts_with("--") {
            if zsh {
                match option {
                    "--no-exec" => noexec = true,
                    "--no-rcs" => no_rcs = true,
                    "--no-globalrcs" | "--verbose" => {}
                    _ => return None,
                }
                at += 1;
                continue;
            }
            return None;
        }
        let cluster = &option[1..];
        let mut take_option_name = false;
        for (index, flag) in cluster.char_indices() {
            let last = index + flag.len_utf8() == cluster.len();
            match flag {
                'n' => noexec = true,
                'f' => {
                    if zsh {
                        no_rcs = true;
                    }
                }
                'v' | 'x' | 'e' | 'u' | 'C' => {}
                'o' if last => take_option_name = true,
                _ => return None,
            }
        }
        if take_option_name {
            match *arguments.get(at + 1)? {
                "noexec" => noexec = true,
                "errexit" | "nounset" | "verbose" | "xtrace" | "noglob" | "noclobber" => {}
                "pipefail" | "posix" if bash => {}
                _ => return None,
            }
            at += 2;
        } else {
            at += 1;
        }
    }
    let file = *arguments.get(at)?;
    if file.is_empty() || stdin_path(file) {
        return None;
    }
    Some(ShellScript {
        file,
        noexec,
        has_arguments: at + 1 < arguments.len(),
        no_rcs,
    })
}

/// The single script file checked by `sh -n`, `bash -n` or `zsh -n`, or `None`
/// when the invocation may execute code, read standard input or use an
/// unrecognized option or impostor executable path.
pub(super) fn check_file<'a>(executable: &str, arguments: &[&'a str]) -> Option<&'a str> {
    let name = system_shell_name(executable)?;
    let script = parse_script(name, arguments)?;
    (script.noexec && !script.has_arguments).then_some(script.file)
}

/// As [`check_file`], additionally requiring a slashless script name to exist
/// in `cwd` under stable filesystem observations so `sh`/`bash`/`zsh` cannot
/// fall back to searching `PATH` for a different file.
pub(super) fn check_file_in_cwd<'a>(
    executable: &str,
    arguments: &[&'a str],
    cwd: &Path,
    stable: bool,
) -> Option<&'a str> {
    let file = check_file(executable, arguments)?;
    if has_path_separator(file) {
        return Some(file);
    }
    (stable && std::fs::metadata(cwd.join(file)).is_ok_and(|metadata| metadata.is_file()))
        .then_some(file)
}

/// The script file invoked by `sh`, `bash` or `zsh` when launching a file
/// operand rather than `-c`, `-s`, `-i`, `-n`, `+` options, login/rc options
/// or standard input.
pub(crate) fn script_file<'a>(executable: &str, arguments: &[&'a str]) -> Option<ScriptRun<'a>> {
    let name = executable.rsplit('/').next().unwrap_or_default();
    if !is_shell_name(name) {
        return None;
    }
    let script = parse_script(name, arguments)?;
    (!script.noexec).then_some(ScriptRun {
        file: script.file,
        no_rcs: script.no_rcs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "table of shell syntax check and script execution forms"
    )]
    fn shell_syntax_checks_and_script_launches_classify_options_consistently() {
        for (executable, arguments, check_expected, run_expected) in [
            (
                "sh",
                &["-n", "scripts/check.sh"][..],
                Some("scripts/check.sh"),
                None,
            ),
            (
                "bash",
                &["-n", "scripts/check.sh"],
                Some("scripts/check.sh"),
                None,
            ),
            (
                "zsh",
                &["-n", "scripts/check.sh"],
                Some("scripts/check.sh"),
                None,
            ),
            ("/bin/sh", &["-n", "check.sh"], Some("check.sh"), None),
            ("/bin/bash", &["-vn", "check.sh"], Some("check.sh"), None),
            ("/usr/bin/zsh", &["-fn", "check.sh"], Some("check.sh"), None),
            (
                "bash",
                &["--norc", "--noprofile", "--posix", "-n", "--", "-weird.sh"],
                Some("-weird.sh"),
                None,
            ),
            (
                "bash",
                &["-o", "noexec", "check.sh"],
                Some("check.sh"),
                None,
            ),
            (
                "bash",
                &["-vo", "noexec", "check.sh"],
                Some("check.sh"),
                None,
            ),
            (
                "zsh",
                &["--no-rcs", "--no-exec", "check.sh"],
                Some("check.sh"),
                None,
            ),
            // Impostor paths never qualify as read-only syntax checks, nor fall through to run.
            ("./bash", &["-n", "check.sh"], None, None),
            ("tools/sh", &["-n", "check.sh"], None, None),
            (
                "/usr/bin/../local/bin/bash",
                &["-n", "check.sh"],
                None,
                None,
            ),
            // Rejected syntax checks with extra operands or + options never fall through to run.
            ("bash", &["-n", "a.sh", "b.sh"], None, None),
            ("bash", &["-n", "+e", "check.sh"], None, None),
            ("bash", &["-n", "+n", "check.sh"], None, None),
            // Plus options are rejected for script execution too so operand indices agree.
            ("bash", &["+e", "check.sh"], None, None),
            // Script file executions (including safe flags, zsh no-rcs, -- and script arguments).
            (
                "sh",
                &["scripts/check.sh"],
                None,
                Some(ScriptRun {
                    file: "scripts/check.sh",
                    no_rcs: false,
                }),
            ),
            (
                "bash",
                &["scripts/check.sh", "arg1", "--flag"],
                None,
                Some(ScriptRun {
                    file: "scripts/check.sh",
                    no_rcs: false,
                }),
            ),
            (
                "zsh",
                &["./scripts/check.sh"],
                None,
                Some(ScriptRun {
                    file: "./scripts/check.sh",
                    no_rcs: false,
                }),
            ),
            (
                "bash",
                &["-e", "check.sh"],
                None,
                Some(ScriptRun {
                    file: "check.sh",
                    no_rcs: false,
                }),
            ),
            (
                "bash",
                &["-eo", "pipefail", "check.sh"],
                None,
                Some(ScriptRun {
                    file: "check.sh",
                    no_rcs: false,
                }),
            ),
            (
                "bash",
                &["--norc", "check.sh"],
                None,
                Some(ScriptRun {
                    file: "check.sh",
                    no_rcs: false,
                }),
            ),
            (
                "zsh",
                &["-f", "check.sh"],
                None,
                Some(ScriptRun {
                    file: "check.sh",
                    no_rcs: true,
                }),
            ),
            (
                "zsh",
                &["--no-rcs", "check.sh"],
                None,
                Some(ScriptRun {
                    file: "check.sh",
                    no_rcs: true,
                }),
            ),
            (
                "bash",
                &["--", "-weird.sh"],
                None,
                Some(ScriptRun {
                    file: "-weird.sh",
                    no_rcs: false,
                }),
            ),
            (
                "bash",
                &["--", "+e"],
                None,
                Some(ScriptRun {
                    file: "+e",
                    no_rcs: false,
                }),
            ),
            // Stdin, missing operand, -c, -s, -i, -l, login/rc options and lone +.
            ("bash", &[], None, None),
            ("bash", &["-n"], None, None),
            ("bash", &["-"], None, None),
            ("bash", &["-n", "-"], None, None),
            ("bash", &["/dev/stdin"], None, None),
            ("bash", &["-n", "/dev/stdin"], None, None),
            ("bash", &["+"], None, None),
            ("bash", &["-c", "echo hi"], None, None),
            ("bash", &["-nc", "echo hi"], None, None),
            ("bash", &["-s"], None, None),
            ("bash", &["-ns", "check.sh"], None, None),
            ("bash", &["-i", "check.sh"], None, None),
            ("bash", &["-ni", "check.sh"], None, None),
            ("bash", &["-l", "check.sh"], None, None),
            ("bash", &["-nl", "check.sh"], None, None),
            ("bash", &["--rcfile", "rc.sh", "-n", "check.sh"], None, None),
            (
                "bash",
                &["--init-file", "rc.sh", "-n", "check.sh"],
                None,
                None,
            ),
            ("sh", &["--posix", "-n", "check.sh"], None, None),
        ] {
            assert_eq!(
                check_file(executable, arguments),
                check_expected,
                "check_file({executable}, {arguments:?})"
            );
            assert_eq!(
                script_file(executable, arguments),
                run_expected,
                "script_file({executable}, {arguments:?})"
            );
        }
    }

    #[test]
    fn slashless_shell_syntax_check_requires_local_file_to_avoid_path_lookup() {
        let dir = assert_fs::TempDir::new().unwrap();
        std::fs::write(dir.path().join("local.sh"), "echo ok\n").unwrap();
        assert_eq!(
            check_file_in_cwd("bash", &["-n", "local.sh"], dir.path(), true),
            Some("local.sh")
        );
        // Unstable filesystem or missing bare name could search PATH.
        assert_eq!(
            check_file_in_cwd("bash", &["-n", "local.sh"], dir.path(), false),
            None
        );
        assert_eq!(
            check_file_in_cwd("bash", &["-n", "missing.sh"], dir.path(), true),
            None
        );
        // Explicit path separator never searches PATH.
        assert_eq!(
            check_file_in_cwd("bash", &["-n", "./missing.sh"], dir.path(), false),
            Some("./missing.sh")
        );
    }
}
