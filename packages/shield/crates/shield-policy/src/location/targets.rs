//! Fixed native operation models. Unknown flags and traversal retain partial coverage.
use super::{Descendants, Target, Targets};
use crate::policy::resolution::normalized::Input;
use std::{fs, path::Path};

/// Recognize the portable reader forms whose parsers need no host observations.
pub(crate) fn container_read(executable: &str, arguments: &[String]) -> bool {
    let leaf = system_leaf(executable);
    match leaf {
        "ls" | "cat" | "head" | "tail" | "wc" => {
            let read = read_operands(leaf, arguments, None);
            read.complete && !read.operands.is_empty() && read.descendants.is_none()
        }
        "find" => find_metadata_listing(arguments),
        _ => false,
    }
}

/// Recognize a fixed reader whose arguments are fully modeled without host
/// observations. These readers open files only for reading, so such a request
/// cannot change the filesystem.
pub(crate) fn fixed_reader(executable: &str, arguments: &[String]) -> bool {
    match system_leaf(executable) {
        leaf @ ("ls" | "cat" | "head" | "tail" | "wc") => {
            read_operands(leaf, arguments, None).complete
        }
        "grep" => grep_parse(arguments, None).complete,
        _ => false,
    }
}

/// Recognize a fully modeled reader or text filter that names no file and
/// starts no directory walk, so it reads only its standard input and its
/// working directory cannot change what it does.
pub(crate) fn stdin_reader(executable: &str, arguments: &[String]) -> bool {
    match system_leaf(executable) {
        leaf @ ("cat" | "head" | "tail" | "wc") => {
            let read = read_operands(leaf, arguments, None);
            read.complete && read.operands.is_empty()
        }
        "grep" => {
            let request = grep_parse(arguments, None);
            request.complete
                && !request.recursive
                && request.reads.is_empty()
                && request.paths().iter().all(|path| *path == "-")
        }
        _ => super::text::stdin_only(executable, arguments),
    }
}

#[cfg(test)]
#[test]
fn stdin_readers_name_no_file() {
    for (executable, args, expected) in [
        ("tail", &["-20"][..], true),
        ("tail", &["-n", "5", "-"][..], true),
        ("/usr/bin/head", &["-c", "10"][..], true),
        ("wc", &["-l"][..], true),
        ("grep", &["-v", "warning"][..], true),
        ("grep", &["-e", "x", "-"][..], true),
        ("jq", &["-r", ".packages[].name"][..], true),
        ("sort", &["-u"][..], true),
        ("tail", &["-20", "note.txt"][..], false),
        ("tail", &["-f"][..], false),
        ("grep", &["-r", "x"][..], false),
        ("grep", &["x", "note.txt"][..], false),
        ("grep", &["-f", "patterns", "x"][..], false),
        ("jq", &["-r", ".", "data.json"][..], false),
        ("sed", &["-n", "w out"][..], false),
        ("ls", &[][..], false),
        ("./tail", &["-1"][..], false),
    ] {
        let arguments: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
        assert_eq!(
            stdin_reader(executable, &arguments),
            expected,
            "{executable} {args:?}"
        );
    }
}

#[cfg(test)]
#[test]
fn fixed_readers_need_fully_modeled_arguments() {
    for (executable, args, expected) in [
        ("tail", &["-1"][..], true),
        ("tail", &["-20"][..], true),
        ("/usr/bin/tail", &["-n", "+5", "note.txt"][..], true),
        ("head", &["-c", "10"][..], true),
        ("grep", &["-v", "x"][..], true),
        ("grep", &["-r", "x", "sub"][..], true),
        ("wc", &["-l"][..], true),
        ("tail", &["-f", "log"][..], false),
        ("tail", &["--follow", "log"][..], false),
        ("grep", &["--unknown", "x"][..], false),
        ("grep", &["x", "-n"][..], false),
        ("./tail", &["-1"][..], false),
        ("tee", &["out"][..], false),
    ] {
        let arguments: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
        assert_eq!(
            fixed_reader(executable, &arguments),
            expected,
            "{executable} {args:?}"
        );
    }
}

#[cfg(test)]
#[test]
fn container_ls_accepts_only_nonrecursive_reads() {
    assert!(container_read("ls", &["-la".into()]));
    assert!(!container_read("ls", &["-R".into()]));
    assert!(container_read("ls", &["--".into(), "-R".into()]));
    // BSD takes a dash word after `-D` as its format, then parses other
    // options and operands than GNU does.
    for format in ["--", "-", "-D", "-R", "-T"] {
        let args = ["-D", format, "dir"].map(String::from);
        assert!(!container_read("ls", &args), "{args:?}");
    }
    // After an operand, BSD lists `-D` and `--` as paths.
    let args = ["dir", "-D", "--", "x"].map(String::from);
    assert!(!container_read("ls", &args));
}

#[cfg(test)]
#[test]
fn ls_d_format_keeps_both_readings_of_later_words() {
    let cwd = assert_fs::TempDir::new().unwrap();
    let read = |args: &[&str]| {
        let args = args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
        read_operands("ls", &args, Some(cwd.path())).complete
    };
    // Only the first `D` in a word takes a format, so `.` is an operand.
    assert!(read(&["-DD", ".", "-a"]));
    // A plain format word is checked, then later dash words are path-checked:
    // GNU with POSIXLY_CORRECT lists them.
    assert!(read(&["-D", "fmt", "-a", "dir"]));
    fs::write(cwd.path().join("-a"), "").unwrap();
    assert!(!read(&["-DD", ".", "-a"]));
    assert!(!read(&["-D", "fmt", "-a", "dir"]));
    fs::write(cwd.path().join("fmt"), "").unwrap();
    assert!(!read(&["-D", "fmt", "dir"]));
}

#[cfg(test)]
#[test]
fn ls_t_keeps_gnu_tab_size_cwd_listing() {
    let check = |args: &[&str], expected: &[&str]| {
        let args = args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
        let read = read_operands("ls", &args, None);
        assert_eq!(read.operands.as_slice(), expected, "{args:?}");
    };
    // BSD lists `8`; GNU takes it as the tab size and lists cwd.
    check(&["-RT", "8"], &["8", "."]);
    check(&["-T", "8", "dir"], &["8", "dir", "."]);
    // An attached tab size consumes nothing, and a trailing `-T` has no value.
    check(&["-T1", "dir"], &["dir"]);
    check(&["dir", "-lT"], &["dir"]);
}

/// The bare name, or the name under `/bin/` or `/usr/bin/`.
fn system_leaf(executable: &str) -> &str {
    executable
        .strip_prefix("/bin/")
        .or_else(|| executable.strip_prefix("/usr/bin/"))
        .unwrap_or(executable)
}

/// A bounded Docker grep read with no working-directory or host observations.
pub(crate) fn container_grep_read(executable: &str, arguments: &[String]) -> bool {
    if system_leaf(executable) != "grep" {
        return false;
    }
    let request = grep_parse(arguments, None);
    let paths = request.paths();
    request.complete
        && !request.recursive
        && request.reads.is_empty()
        && !paths.is_empty()
        && paths.iter().all(|path| path.starts_with('/'))
}

#[cfg(all(test, any(unix, windows)))]
#[test]
fn container_grep_requires_explicit_nonrecursive_file_operands() {
    for (executable, args, expected) in [
        ("grep", &["pattern", "/acme/input"][..], true),
        (
            "/usr/bin/grep",
            &["-E", "-e", "pattern", "/one", "/two"][..],
            true,
        ),
        ("grep", &["-d", "skip", "pattern", "/acme/input"][..], true),
        ("grep", &["-r", "pattern", "/acme/input"][..], false),
        (
            "grep",
            &["-d", "recurse", "pattern", "/acme/input"][..],
            false,
        ),
        (
            "grep",
            &["--directories=recurse", "pattern", "/acme/input"][..],
            false,
        ),
        ("grep", &["pattern", "/acme/input", "relative"][..], false),
        ("grep", &["pattern", "/acme/input", "-"][..], false),
        ("grep", &["pattern", "/acme/input", "-n"][..], false),
        ("grep", &["-f", "/acme/patterns", "/acme/input"][..], false),
        ("grep", &["pattern"][..], false),
        ("/acme/grep", &["pattern", "/acme/input"][..], false),
    ] {
        let arguments: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
        assert_eq!(
            container_grep_read(executable, &arguments),
            expected,
            "{executable} {args:?}"
        );
    }
}

/// `alone` reports that the request runs no other operation, which lets a
/// missing in-place input count as absent; see [`super::text::collect`].
/// `stable` means shell effects have not invalidated missing-path observations.
pub(super) fn collect(input: &Input, cwd: &Path, alone: bool, stable: bool) -> Targets {
    match input {
        Input::File {
            action,
            sources,
            destination,
            recursive,
            ..
        } => resources(
            action,
            sources,
            destination.as_deref(),
            *recursive,
            false,
            false,
            cwd,
        ),
        Input::Argv {
            executable,
            arguments,
            ..
        } => argv(executable, arguments, cwd, alone, stable),
        _ => Targets {
            items: vec![],
            complete: false,
            ..Targets::default()
        },
    }
}

pub(super) fn argv(
    executable: &str,
    arguments: &[String],
    cwd: &Path,
    alone: bool,
    stable: bool,
) -> Targets {
    if let Some(file) = super::node_check_file(
        executable,
        &arguments.iter().map(String::as_str).collect::<Vec<_>>(),
    ) {
        return resources("read", &[file.into()], None, false, false, false, cwd);
    }
    if let Some(targets) = super::text::collect(executable, arguments, cwd, alone, stable) {
        return targets;
    }
    let path = Path::new(executable);
    let leaf = if [
        "rm", "rmdir", "cp", "mv", "cat", "head", "tail", "wc", "ls", "grep", "rg", "find",
        "mkdir", "touch", "tee", "ln", "chmod", "chown", "git",
    ]
    .contains(&executable)
    {
        executable
    } else if path.is_absolute()
        && [Path::new("/bin"), Path::new("/usr/bin")]
            .contains(&path.parent().unwrap_or(Path::new("")))
    {
        path.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
    } else {
        ""
    };
    if ["cat", "head", "tail", "wc", "ls"].contains(&leaf) {
        return read_argv(leaf, arguments, cwd);
    }
    if leaf == "rg" {
        return rg_argv(arguments, cwd, stable);
    }
    if leaf == "grep" {
        return grep_argv(arguments, cwd, stable);
    }
    if leaf == "find" {
        return find_argv(arguments, cwd);
    }
    if leaf == "git" {
        return super::git::output(arguments, cwd, stable);
    }
    if leaf == "touch" {
        let words: Vec<_> = arguments.iter().map(String::as_str).collect();
        let footprint = super::touch::parse("touch", &words).expect("known touch name");
        let mut complete = footprint.complete;
        let mut items = Vec::new();
        for (action, role, path) in footprint
            .reference
            .into_iter()
            .map(|path| ("read", "source", path))
            .chain(
                footprint
                    .destinations
                    .into_iter()
                    .map(|path| ("write", "destination", path)),
            )
        {
            items.push(Target {
                action,
                role,
                path: super::join_operand(cwd, path, &mut complete),
                recursive: false,
                descendants: Descendants::All,
                follow: true,
            });
        }
        return Targets {
            items,
            complete,
            ..Targets::default()
        };
    }
    if leaf == "mkdir" {
        return mkdir_argv(arguments, cwd);
    }
    if let Some(targets) = super::writers::collect(leaf, arguments, cwd) {
        return targets;
    }
    destructive_argv(leaf, arguments, cwd)
}

fn destructive_argv(leaf: &str, arguments: &[String], cwd: &Path) -> Targets {
    let action = match leaf {
        "rm" | "rmdir" => "remove",
        "cp" => "copy",
        "mv" => "move",
        _ => {
            return Targets {
                items: vec![],
                complete: false,
                ..Targets::default()
            };
        }
    };
    let mut operands = Vec::new();
    let mut options = true;
    let mut recursive = false;
    let mut no_directory = false;
    let mut target_directory = None;
    let mut complete = cfg!(any(unix, windows));
    let mut forced_copy = false;
    let mut position = 0;
    while position < arguments.len() {
        let argument = &arguments[position];
        if options && argument == "--" {
            options = false;
        } else if options && argument.starts_with('-') && argument != "-" {
            if cfg!(target_os = "linux")
                && ["--no-target-directory", "-T"].contains(&argument.as_str())
            {
                no_directory = true;
            } else if cfg!(target_os = "linux")
                && ["--target-directory", "-t"].contains(&argument.as_str())
            {
                position += 1;
                target_directory = arguments.get(position).cloned();
                complete &= target_directory.is_some();
            } else if cfg!(target_os = "linux") && argument.starts_with("--target-directory=") {
                target_directory = argument
                    .strip_prefix("--target-directory=")
                    .map(str::to_owned);
            } else if argument.starts_with('-') && !argument.starts_with("--") {
                for flag in argument[1..].bytes() {
                    match flag {
                        b'r' | b'R' if leaf != "mv" && leaf != "rmdir" => recursive = true,
                        b'f' if leaf != "rmdir" => forced_copy |= leaf == "cp",
                        b'i' | b'v' if leaf != "rmdir" => {}
                        b'n' if leaf == "cp" || leaf == "mv" => {}
                        _ => complete = false,
                    }
                }
            } else if cfg!(target_os = "linux") {
                match argument.as_str() {
                    "--recursive" if leaf == "rm" || leaf == "cp" => recursive = true,
                    "--force" if leaf != "rmdir" => forced_copy |= leaf == "cp",
                    "--verbose" | "--interactive" if leaf != "rmdir" => {}
                    "--preserve-root" | "--no-preserve-root" if leaf == "rm" => {}
                    _ => complete = false,
                }
            } else {
                complete = false;
            }
        } else {
            operands.push(argument.clone());
        }
        position += 1;
    }
    let destination = if action == "remove" {
        None
    } else {
        target_directory.or_else(|| operands.pop())
    };
    let mut result = resources(
        action,
        &operands,
        destination.as_deref(),
        recursive,
        no_directory,
        forced_copy,
        cwd,
    );
    result.complete &= complete;
    result
}

// Explicit portable read forms. No monitoring, option-file loading or helper
// execution is inferred from an unfamiliar option. `ls -R` lists every
// descendant it reaches without following descendant links; GNU and BSD ls skip
// hidden names at every depth unless -a or -A lists them.
fn read_argv(leaf: &str, arguments: &[String], cwd: &Path) -> Targets {
    let read = read_operands(leaf, arguments, Some(cwd));
    let mut complete = read.complete && cfg!(any(unix, windows));
    let recursive = read.descendants.is_some();
    let descendants = read.descendants.unwrap_or(Descendants::All);
    Targets {
        items: read
            .operands
            .into_iter()
            .map(|path| Target {
                action: "read",
                role: "source",
                path: super::join_operand(cwd, path, &mut complete),
                recursive,
                descendants,
                follow: true,
            })
            .collect(),
        complete,
        ..Targets::default()
    }
}

struct ReadOperands<'a> {
    operands: Vec<&'a str>,
    complete: bool,
    /// The descendants reached by a recursive listing, if requested.
    descendants: Option<Descendants>,
}

/// `cwd` is `None` when no host path can be observed, as for container reads.
fn read_operands<'a>(leaf: &str, arguments: &'a [String], cwd: Option<&Path>) -> ReadOperands<'a> {
    let (flags, takes_count) = match leaf {
        "cat" => ("benstuvET", false),
        "head" | "tail" => ("qv", true),
        "wc" => ("clmw", false),
        "ls" => ("aAdDFhilmnpqrRsStT1", false),
        _ => ("", false),
    };
    // GNU readers move options written after operands to the front; BSD and
    // macOS readers stop parsing at the first operand, so a later option-like
    // word (or `--`) is a path there. Both readings agree only when no such
    // path exists. Without this check, `ls src -l` would list an unchecked
    // folder named `-l` on macOS.
    let mut operands = Vec::new();
    let mut seen_operand = false;
    let (mut recursive, mut hidden) = (false, false);
    let mut options = true;
    let mut complete = true;
    let mut position = 0;
    let mut gnu_tab_width = false;
    while position < arguments.len() {
        let argument = &arguments[position];
        let late = seen_operand && options && argument.starts_with('-') && argument != "-";
        complete &= !(late && names_a_path(cwd, argument));
        if options && argument == "--" {
            options = false;
        } else if position == 0
            && takes_count
            && argument.len() > 1
            && argument.starts_with('-')
            && argument.bytes().skip(1).all(|b| b.is_ascii_digit())
        {
            // The historical `head -50` count, accepted only as the first argument.
        } else if options && argument.starts_with('-') && argument != "-" {
            complete &= !argument.starts_with("--");
            let mut short = argument.as_bytes()[1..].iter();
            while let Some(&flag) = short.next() {
                if takes_count && b"nc".contains(&flag) {
                    let attached = short.as_slice();
                    let count = if attached.is_empty() {
                        // A late count's value would be another operand on BSD.
                        complete &= !late;
                        position += 1;
                        arguments.get(position).map(String::as_bytes)
                    } else {
                        Some(attached)
                    };
                    // tail also counts from the start with `+N`.
                    let count = count.map(|v| match v {
                        [b'+', rest @ ..] if leaf == "tail" => rest,
                        _ => v,
                    });
                    complete &=
                        count.is_some_and(|v| !v.is_empty() && v.iter().all(u8::is_ascii_digit));
                    break;
                }
                complete &= flags.as_bytes().contains(&flag);
                // `-d` stops Apple's ls from recursing in either order, but GNU's
                // ordering is unverified, so `-dR` stays a recursive read: it
                // can only deny more than ls reads, never less.
                recursive |= flag == b'R';
                hidden |= b"aA".contains(&flag);
            }
            // BSD `-D FORMAT` changes time output: the first `D` in a word
            // takes the rest of the word, or else the next word, as its
            // format. GNU `-D` takes no value, so attached letters are still
            // parsed as flags above. A separate format must be a plain word
            // that names no existing path GNU would list; a dash word there is
            // an option to GNU but a format to BSD, which then parses
            // different options and operands, so it is unchecked. GNU with
            // POSIXLY_CORRECT stops at the format word, so later dash words
            // are path-checked like options after an operand.
            if leaf == "ls" && argument.find('D') == Some(argument.len() - 1) {
                match arguments.get(position + 1) {
                    Some(value) if !value.starts_with('-') => {
                        complete &= !late && !names_a_path(cwd, value);
                        seen_operand = true;
                        position += 1;
                    }
                    _ => complete = false,
                }
            }
            // GNU `-T COLS` takes the next word as a tab size when the word's
            // first `T` ends it, while BSD `-T` takes none. Keep BSD's reading
            // of that word and add GNU's cwd listing, which follows when the
            // tab size was its only apparent operand.
            if leaf == "ls"
                && argument.find('T') == Some(argument.len() - 1)
                && position + 1 < arguments.len()
            {
                gnu_tab_width = true;
            }
        } else {
            seen_operand = true;
            if argument != "-" || leaf == "ls" {
                operands.push(argument.as_str());
            }
        }
        position += 1;
    }
    if leaf == "ls" && (operands.is_empty() || gnu_tab_width) && !operands.contains(&".") {
        operands.push(".");
    }
    ReadOperands {
        operands,
        complete,
        descendants: recursive.then(|| listing_descendants(hidden, superuser_lists_hidden())),
    }
}

/// What a recursive `ls` reaches: visible names only, unless it lists hidden
/// ones too. Choosing `Visible` for a listing that shows hidden names would let
/// it walk into hidden excluded folders such as `.ssh`.
fn listing_descendants(hidden: bool, superuser_lists_hidden: bool) -> Descendants {
    if hidden || superuser_lists_hidden {
        Descendants::Present
    } else {
        Descendants::Visible
    }
}

/// BSD and macOS `ls` set `-A` automatically for the superuser (`-I` turns it
/// off and stays unmodeled here). GNU `ls` does not, so Linux keeps plain `-R`
/// limited to visible names for root as well.
fn superuser_lists_hidden() -> bool {
    // Apple's ls tests the real UID: `getuid() == 0 && !f_noautodot`.
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        rustix::process::getuid().is_root()
    }
    #[cfg(not(all(unix, not(target_os = "linux"))))]
    {
        false
    }
}

#[cfg(test)]
#[test]
fn a_listing_that_shows_hidden_names_reaches_every_existing_entry() {
    assert!(listing_descendants(false, false) == Descendants::Visible);
    assert!(listing_descendants(true, false) == Descendants::Present);
    assert!(listing_descendants(false, true) == Descendants::Present);
}

/// grep's short flags in GNU grep 3 and BSD grep, which change only how
/// patterns match, what is printed or how input is decoded. Digits form the
/// `-NUM` context count. `-r` also starts a walk.
const GREP_SHORT_FLAGS: &str = "EFGPiyvwxcLloqsbHhnTZzaIUuJMXpVr0123456789";
/// grep's short options taking a value.
const GREP_SHORT_VALUED: &str = "efmABCdD";
/// grep's long options, by kind. Names not listed are unknown. GNU and BSD
/// grep accept a unique abbreviation of any long name, so `unmodeled` names
/// take part in abbreviation and then leave the request unmodeled.
const GREP_LONG_FLAGS: &str = "extended-regexp fixed-strings basic-regexp perl-regexp \
    ignore-case no-ignore-case word-regexp line-regexp null-data no-messages invert-match \
    version help byte-offset line-buffered line-number with-filename no-filename \
    only-matching quiet silent text count files-without-match files-with-matches \
    initial-tab null recursive binary no-group-separator unix-byte-offsets bz2decompress \
    decompress lzma xz mmap";
const GREP_LONG_VALUED: &str = "regexp file max-count label after-context before-context \
    directories devices binary-files include exclude exclude-from exclude-dir group-separator";
/// Optional values are attached only and never take the next word.
const GREP_LONG_OPTIONAL: &str = "color colour";
/// `--context` takes a required value in GNU grep and an optional one in BSD
/// grep, so only its attached form is modeled.
/// `--dereference-recursive` follows descendant links.
const GREP_LONG_UNMODELED: &str = "context dereference-recursive";

/// grep's long option named exactly or by a unique abbreviation.
fn grep_long(name: &str) -> Option<&'static str> {
    let names = || {
        [
            GREP_LONG_FLAGS,
            GREP_LONG_VALUED,
            GREP_LONG_OPTIONAL,
            GREP_LONG_UNMODELED,
        ]
        .into_iter()
        .flat_map(str::split_whitespace)
    };
    if let Some(exact) = names().find(|item| *item == name) {
        return Some(exact);
    }
    let mut prefixed = names().filter(|item| !name.is_empty() && item.starts_with(name));
    match (prefixed.next(), prefixed.next()) {
        (Some(only), None) => Some(only),
        _ => None,
    }
}

/// An option value taken from the next word. `POSIXLY_CORRECT` would make that
/// word an operand when the option follows one, so a late option's value is
/// modeled only when it names no existing path: then both readings read the
/// same files, and the POSIX reading only reports the missing ones.
fn grep_next<'a>(
    arguments: &mut std::slice::Iter<'a, String>,
    late: bool,
    cwd: Option<&Path>,
    complete: &mut bool,
) -> Option<&'a str> {
    let value = arguments.next().map(String::as_str);
    *complete &= value.is_some_and(|value| !late || !names_a_path(cwd, value));
    value
}

/// Whether `word` may name an existing path from `cwd`; always when no host
/// path can be observed.
fn names_a_path(cwd: Option<&Path>, word: &str) -> bool {
    cwd.is_none_or(|cwd| cwd.join(word).symlink_metadata().is_ok())
}

/// A short option cluster's flags and its final valued option, if any, with
/// the attached rest of the word: whether `-r` appears, whether every flag is
/// one grep defines, and the valued option.
fn grep_short(argument: &str) -> (bool, bool, Option<(char, &str)>) {
    let mut recursive = false;
    let mut known = true;
    for (index, flag) in argument[1..].char_indices() {
        if GREP_SHORT_VALUED.contains(flag) {
            return (recursive, known, Some((flag, &argument[index + 2..])));
        }
        recursive |= flag == 'r';
        known &= GREP_SHORT_FLAGS.contains(flag);
    }
    (recursive, known, None)
}

/// A grep request parsed as GNU and BSD grep parse it.
pub(crate) struct GrepRequest<'a> {
    operands: Vec<&'a str>,
    /// Pattern and exclusion files read besides the searched paths.
    pub(crate) reads: Vec<&'a str>,
    recursive: bool,
    pattern_given: bool,
    complete: bool,
}

impl<'a> GrepRequest<'a> {
    fn paths(&self) -> &[&'a str] {
        self.operands
            .get(usize::from(!self.pattern_given)..)
            .unwrap_or_default()
    }

    /// Records what a valued option changes; other values shape output only.
    fn valued(&mut self, name: &str, value: Option<&'a str>) {
        match (name, value) {
            ("regexp", _) => self.pattern_given = true,
            ("file", Some(file)) => {
                self.pattern_given = true;
                if file != "-" {
                    self.reads.push(file);
                }
            }
            ("exclude-from", Some(file)) => self.reads.push(file),
            ("directories", Some("recurse")) => self.recursive = true,
            ("directories", Some("read" | "skip")) => {}
            // GNU accepts abbreviated modes and BSD accepts case variants.
            // Neither may be mistaken for a complete stdin-only operation.
            ("directories", _) => self.complete = false,
            _ => {}
        }
    }
}

pub(crate) fn grep_parse<'a>(arguments: &'a [String], cwd: Option<&Path>) -> GrepRequest<'a> {
    let listed = |list: &str, word: &str| list.split_whitespace().any(|item| item == word);
    let mut request = GrepRequest {
        operands: Vec::new(),
        reads: Vec::new(),
        recursive: false,
        pattern_given: false,
        complete: cfg!(any(unix, windows)),
    };
    let mut options = true;
    let mut arguments = arguments.iter();
    while let Some(argument) = arguments.next() {
        if !options || argument == "-" || !argument.starts_with('-') {
            request.operands.push(argument.as_str());
            continue;
        }
        let late = !request.operands.is_empty();
        request.complete &= !late || !names_a_path(cwd, argument);
        if argument == "--" {
            options = false;
        } else if let Some(long) = argument.strip_prefix("--") {
            let (given, attached) = long
                .split_once('=')
                .map_or((long, None), |(name, value)| (name, Some(value)));
            let Some(name) = grep_long(given) else {
                request.complete = false;
                continue;
            };
            if listed(GREP_LONG_FLAGS, name) {
                request.complete &= attached.is_none();
                request.recursive |= name == "recursive";
            } else if listed(GREP_LONG_UNMODELED, name) {
                request.complete &= name == "context" && attached.is_some();
            } else if !listed(GREP_LONG_OPTIONAL, name) {
                let value = match attached {
                    Some(value) => Some(value),
                    None => grep_next(&mut arguments, late, cwd, &mut request.complete),
                };
                request.valued(name, value);
            }
        } else {
            let (recursive, known, valued) = grep_short(argument);
            request.recursive |= recursive;
            request.complete &= known;
            let Some((flag, attached)) = valued else {
                continue;
            };
            if flag == 'C' && attached.is_empty() {
                // BSD grep's -C takes only an attached count; GNU's takes the
                // next word, so a bare -C could consume the pattern or not.
                request.complete = false;
                continue;
            }
            let value = if attached.is_empty() {
                grep_next(&mut arguments, late, cwd, &mut request.complete)
            } else {
                Some(attached)
            };
            let name = match flag {
                'e' => "regexp",
                'f' => "file",
                'd' => "directories",
                _ => "",
            };
            request.valued(name, value);
        }
    }
    request
}

// grep reads its file operands, `-f`/`--file` pattern files and GNU
// `--exclude-from` files; nothing else it accepts reads, writes or runs
// anything, so every other option is parsed for its arity and allowed.
// Explicit operands follow their leaf links. A recursive grep (-r, or
// `-d recurse`) reads every existing descendant, hidden ones too, since grep
// honours no ignore files; GNU and BSD walks follow no descendant links.
// Include/exclude filters only narrow it and receive no credit. Without a
// path, GNU walks the working directory and BSD reads its input, so the walk
// is checked. -R, BSD -S and -O follow links and stay unmodeled, as do options
// grep does not define. A pattern given with -e or -f makes every operand a
// path. Without file operands grep reads only its standard input. GNU and BSD
// grep move options written after operands to the front, unless
// POSIXLY_CORRECT makes them operands: a later option naming an existing path,
// or taking its value from the next word, stays unmodeled. Without recursion
// grep opens a directory operand and reads no entry, but BSD grep honours an
// ambient GREP_OPTIONS that can add -r, so every directory operand is checked
// as the walk -r would make. A missing operand or auxiliary file reads nothing
// while no earlier shell operation can create it (`stable`); the resolver
// still checks its ancestors, links, roots and exclusions, and a recursive
// search keeps every possible descendant.
fn grep_argv(arguments: &[String], cwd: &Path, stable: bool) -> Targets {
    let request = grep_parse(arguments, Some(cwd));
    let mut paths: Vec<&str> = request
        .paths()
        .iter()
        .copied()
        .filter(|operand| *operand != "-")
        .collect();
    let GrepRequest {
        reads,
        recursive,
        mut complete,
        ..
    } = request;
    if recursive && paths.is_empty() {
        paths.push(".");
    }
    let reads_input = paths.is_empty();
    let mut items = Vec::new();
    let mut unavailable = Vec::new();
    for (operand, searched) in reads
        .into_iter()
        .map(|file| (file, false))
        .chain(paths.into_iter().map(|path| (path, true)))
    {
        let path = super::join_operand(cwd, operand, &mut complete);
        let metadata = fs::metadata(&path);
        let issue = metadata_issue(&metadata);
        let missing = issue == Some("not_found");
        let directory = metadata.is_ok_and(|m| m.is_dir());
        let walks = searched && (directory || recursive && missing);
        if let Some(code) = issue {
            unavailable.push((path.clone(), code));
        }
        complete &= issue.is_none() || missing && stable;
        items.push(Target {
            action: "read",
            role: "source",
            path,
            recursive: walks,
            descendants: match (walks, missing) {
                (true, false) => Descendants::Present,
                (true, true) => Descendants::All,
                (false, _) => Descendants::Visible,
            },
            follow: true,
        });
    }
    Targets {
        items,
        complete,
        reads_input,
        unavailable,
        ..Targets::default()
    }
}

// Ripgrep 15 accepts options anywhere before `--`: short clusters (`-inw`),
// attached values (`-g*.rs`, `-A3`) and `--name=VALUE`. Ambient configuration
// is trusted; --no-config is optional. Helper programs (--pre, --pre-glob,
// -z/--search-zip, --hostname-bin), link following (-L/--follow) and options
// ripgrep does not define stay outside this model. Pattern and ignore files
// (-f, --ignore-file) are read like explicit files. Ignore-file negations,
// -g/--iglob globs and --hidden can include hidden entries, so their footprints
// include every existing descendant. --files lists names only: without
// --no-ignore, every existing descendant counts, so an existing excluded
// directory still blocks it. Without a path, ripgrep walks the cwd unless
// piped_rg applies. Types (-t) select after hidden entries are skipped.
fn rg_argv(arguments: &[String], cwd: &Path, stable: bool) -> Targets {
    rg_model(arguments, cwd, stable, false)
}

/// Model `rg` whose descriptor 0 the shell analyzer established as a pipe: a
/// pathless content search reads stdin instead of walking the cwd.
pub(super) fn piped_rg(input: &Input, cwd: &Path, stable: bool) -> Option<Targets> {
    let Input::Argv {
        executable,
        arguments,
        ..
    } = input
    else {
        return None;
    };
    (system_leaf(executable) == "rg").then(|| rg_model(arguments, cwd, stable, true))
}

/// None means the options leave the content search scope unverified.
/// A names-only listing has an empty scope.
type ContentSearchScope<'a> = Option<Vec<(&'a str, bool)>>;

/// Whether a ripgrep request lists names (`--files`) instead of searching
/// content. In a modeled request, `--files` as an option value or operand does
/// not count; an unmodeled request counts any `--files` word.
#[must_use]
pub fn rg_lists_names(arguments: &[&str]) -> bool {
    let owned: Vec<String> = arguments.iter().map(|&word| word.to_owned()).collect();
    let request = rg_parse(&owned);
    request.files || !request.modeled && arguments.contains(&"--files")
}

/// Explicit auxiliary files and the content search scope.
#[must_use]
pub fn search_paths<'a>(
    leaf: &str,
    arguments: &'a [String],
    cwd: &Path,
    piped: bool,
) -> (Vec<&'a str>, ContentSearchScope<'a>) {
    let (reads, paths, recursive, complete) = if leaf == "rg" {
        let request = rg_parse(arguments);
        if request.modeled && (request.files || piped && request.uses_piped_input()) {
            return (request.reads, Some(Vec::new()));
        }
        let paths = request.paths().to_vec();
        (request.reads, paths, true, request.modeled)
    } else {
        let request = grep_parse(arguments, Some(cwd));
        let paths = request.paths().to_vec();
        (request.reads, paths, request.recursive, request.complete)
    };
    let paths = complete.then(|| {
        if paths.is_empty() && recursive {
            vec![(".", true)]
        } else {
            paths
                .into_iter()
                .filter(|path| *path != "-")
                .map(|path| (path, recursive && !cwd.join(path).is_file()))
                .collect()
        }
    });
    (reads, paths)
}

/// Ripgrep's short flags that change neither what it reads nor which program runs.
const RG_SHORT_FLAGS: &str = "sivxFUPSawbnN0opqHIcl";
/// Ripgrep's short options taking a value, with their long names.
const RG_SHORT_VALUED: [(char, &str); 14] = [
    ('e', "regexp"),
    ('f', "file"),
    ('E', "encoding"),
    ('m', "max-count"),
    ('j', "threads"),
    ('g', "glob"),
    ('d', "max-depth"),
    ('t', "type"),
    ('T', "type-not"),
    ('A', "after-context"),
    ('B', "before-context"),
    ('C', "context"),
    ('M', "max-columns"),
    ('r', "replace"),
];
/// Ripgrep's long options taking a value.
const RG_LONG_VALUED: &str = "regexp file pre pre-glob dfa-size-limit encoding engine max-count \
    regex-size-limit threads glob iglob ignore-file max-depth max-filesize type type-not type-add \
    type-clear after-context before-context color colors context context-separator \
    field-context-separator field-match-separator hostname-bin hyperlink-format max-columns \
    path-separator replace sort sortr generate";
/// Ripgrep's long flags that change neither what it reads nor which program
/// runs. Their `--no-` negations, and the positive forms of `--no-` flags here,
/// only restore defaults.
const RG_LONG_FLAGS: &str = "case-sensitive crlf fixed-strings ignore-case invert-match \
    line-regexp mmap multiline multiline-dotall no-unicode null-data pcre2 smart-case \
    stop-on-nonmatch text word-regexp auto-hybrid-regex no-pcre2-unicode binary \
    glob-case-insensitive ignore-file-case-insensitive no-ignore-dot no-ignore-exclude \
    no-ignore-files no-ignore-global no-ignore-parent no-ignore-vcs no-require-git \
    one-file-system block-buffered byte-offset column heading include-zero line-buffered \
    line-number no-line-number max-columns-preview null only-matching passthru pretty quiet \
    trim vimgrep with-filename no-filename sort-files count count-matches files-with-matches \
    files-without-match json debug no-ignore-messages no-messages stats trace no-config";
/// Ripgrep's options that run other programs, follow links or print
/// information without searching, which no target describes.
const RG_UNMODELED: &str =
    "pre pre-glob hostname-bin follow search-zip help version type-list pcre2-version generate";

/// The filters that decide which descendants a ripgrep walk can reach.
#[derive(Default)]
struct RgFilters {
    hidden: bool,
    no_ignore: bool,
    /// Glob selections override ripgrep's other filters, hidden ones too.
    selects: bool,
}

impl RgFilters {
    /// Without ignore files, globs or hidden entries, the walk skips hidden
    /// descendants; otherwise it can reach every existing one.
    fn descendants(&self) -> Descendants {
        if self.no_ignore && !self.selects && !self.hidden {
            Descendants::Visible
        } else {
            Descendants::Present
        }
    }
}

/// Where a ripgrep search takes its patterns from.
#[derive(Default, PartialEq)]
enum RgPattern {
    /// The first operand.
    #[default]
    Operand,
    /// `-e` or a `-f` file, so every operand is a path.
    Option,
    /// `-f -`: the standard input holds patterns, not searched data.
    Input,
}

/// A ripgrep request parsed as ripgrep does. `modeled` is false for an
/// option outside the model or a missing value.
#[derive(Default)]
struct RgRequest<'a> {
    operands: Vec<&'a str>,
    pattern: RgPattern,
    files: bool,
    filters: RgFilters,
    reads: Vec<&'a str>,
    unrestricted: u8,
    modeled: bool,
}

impl<'a> RgRequest<'a> {
    /// The searched paths: every operand for a listing or an option-given
    /// pattern, otherwise the operands after the pattern.
    fn paths(&self) -> &[&'a str] {
        if self.files || self.pattern != RgPattern::Operand {
            &self.operands
        } else {
            self.operands.get(1..).unwrap_or_default()
        }
    }

    fn has_pattern(&self) -> bool {
        self.pattern != RgPattern::Operand || !self.operands.is_empty()
    }

    fn uses_piped_input(&self) -> bool {
        self.modeled
            && !self.files
            && self.has_pattern()
            && self.pattern != RgPattern::Input
            && self.paths().is_empty()
    }

    fn value(&mut self, name: &str, value: Option<&'a str>) {
        let Some(value) = value else {
            self.modeled = false;
            return;
        };
        match name {
            "regexp" if self.pattern == RgPattern::Operand => self.pattern = RgPattern::Option,
            "regexp" => {}
            "file" if value == "-" => self.pattern = RgPattern::Input,
            "file" => {
                if self.pattern == RgPattern::Operand {
                    self.pattern = RgPattern::Option;
                }
                self.reads.push(value);
            }
            // --no-ignore leaves these files in force, and their `!` lines can
            // include hidden entries, as globs can.
            "ignore-file" => {
                self.reads.push(value);
                self.filters.selects = true;
            }
            "glob" | "iglob" => self.filters.selects = true,
            _ if listed(RG_UNMODELED, name) => self.modeled = false,
            _ => {}
        }
    }

    fn flag(&mut self, name: &str) {
        let known = |name: &str| listed(RG_LONG_FLAGS, name) || listed(RG_LONG_VALUED, name);
        match name {
            "hidden" => self.filters.hidden = true,
            "no-hidden" => self.filters.hidden = false,
            "no-ignore" => self.filters.no_ignore = true,
            "ignore" => self.filters.no_ignore = false,
            "files" => self.files = true,
            "unrestricted" => self.unrestricted(),
            _ if listed(RG_UNMODELED, name) => self.modeled = false,
            _ if listed(RG_LONG_FLAGS, name) => {}
            _ if name
                .strip_prefix("no-")
                .is_some_and(|base| known(base) || listed(RG_UNMODELED, base)) => {}
            _ if known(&format!("no-{name}")) => {}
            _ => self.modeled = false,
        }
    }

    /// Each -u lifts one filter level: ignore files, then hidden entries,
    /// then binary files.
    fn unrestricted(&mut self) {
        self.unrestricted = self.unrestricted.saturating_add(1);
        self.filters.no_ignore = true;
        self.filters.hidden |= self.unrestricted >= 2;
    }
}

fn listed(list: &str, word: &str) -> bool {
    list.split_whitespace().any(|item| item == word)
}

fn rg_parse(arguments: &[String]) -> RgRequest<'_> {
    let mut request = RgRequest {
        modeled: true,
        ..RgRequest::default()
    };
    let mut options = true;
    let mut words = arguments.iter().map(String::as_str);
    while let Some(word) = words.next() {
        if !options || word == "-" || !word.starts_with('-') {
            request.operands.push(word);
        } else if word == "--" {
            options = false;
        } else if let Some(long) = word.strip_prefix("--") {
            let (name, attached) = long
                .split_once('=')
                .map_or((long, None), |(name, value)| (name, Some(value)));
            if listed(RG_LONG_VALUED, name) {
                let value = attached.or_else(|| words.next());
                request.value(name, value);
            } else if attached.is_some() {
                request.modeled = false;
            } else {
                request.flag(name);
            }
        } else {
            for (index, flag) in word.char_indices().skip(1) {
                if let Some((_, name)) = RG_SHORT_VALUED.iter().find(|(short, _)| *short == flag) {
                    let attached = &word[index + flag.len_utf8()..];
                    // ripgrep drops one `=` before an attached value: `-f=x` reads `x`.
                    let attached = attached.strip_prefix('=').unwrap_or(attached);
                    let value = if attached.is_empty() {
                        words.next()
                    } else {
                        Some(attached)
                    };
                    request.value(name, value);
                    break;
                }
                match flag {
                    '.' => request.filters.hidden = true,
                    'u' => request.unrestricted(),
                    _ if RG_SHORT_FLAGS.contains(flag) => {}
                    _ => request.modeled = false,
                }
            }
        }
    }
    request
}

fn rg_model(arguments: &[String], cwd: &Path, stable: bool, piped: bool) -> Targets {
    let request = rg_parse(arguments);
    let mut complete =
        cfg!(any(unix, windows)) && request.modeled && (request.files || request.has_pattern());
    let reads_input = piped && request.uses_piped_input();
    let paths = match request.paths() {
        [] if !reads_input => &["."][..],
        paths => paths,
    };
    let descendants = request.filters.descendants();
    let mut unavailable = Vec::new();
    let mut items = Vec::new();
    for (operand, searched) in paths
        .iter()
        .map(|path| (*path, true))
        .chain(request.reads.iter().map(|path| (*path, false)))
    {
        let path = super::join_operand(cwd, operand, &mut complete);
        let metadata = fs::metadata(&path);
        let issue = metadata_issue(&metadata);
        let missing = issue == Some("not_found");
        let recursive = searched && (missing || metadata.as_ref().is_ok_and(fs::Metadata::is_dir));
        if let Some(code) = issue {
            unavailable.push((path.clone(), code));
        }
        // Absence is usable only before shell operations can create or redirect
        // the path. Ancestor/link checks and possible directory footprints still apply.
        complete &= operand != "-"
            && if missing {
                stable
            } else {
                recursive || metadata.is_ok_and(|m| m.is_file())
            };
        items.push(Target {
            action: "read",
            role: "source",
            path,
            recursive,
            descendants: if searched && missing && matches!(descendants, Descendants::Present) {
                Descendants::All
            } else {
                descendants
            },
            follow: true,
        });
    }
    Targets {
        items,
        complete,
        reads_input,
        unavailable,
        ..Targets::default()
    }
}

/// Why a read operand's followed metadata is not a regular file or directory,
/// as a bounded cause without the raw OS error.
pub(super) fn metadata_issue(metadata: &std::io::Result<fs::Metadata>) -> Option<&'static str> {
    match metadata {
        Ok(m) if m.is_dir() || m.is_file() => None,
        Ok(_) => Some("unsupported_file_type"),
        Err(error) => Some(match error.kind() {
            std::io::ErrorKind::NotFound => "not_found",
            std::io::ErrorKind::PermissionDenied => "permission_denied",
            std::io::ErrorKind::NotADirectory => "not_directory",
            _ => "unresolved",
        }),
    }
}

// find's default physical walk lists existing entries without following
// descendant links. Start points follow their own links, which can only widen
// the checked footprint. Actions, output files, link-following options and
// reference-file tests are unmodeled.
fn find_argv(arguments: &[String], cwd: &Path) -> Targets {
    let syntax = find_syntax(arguments.iter().map(String::as_str));
    let mut complete = syntax.listing && cfg!(any(unix, windows));
    Targets {
        items: syntax
            .starts
            .into_iter()
            .map(|start| Target {
                action: "read",
                role: "source",
                path: super::join_operand(cwd, start, &mut complete),
                recursive: true,
                descendants: Descendants::Present,
                follow: true,
            })
            .collect(),
        complete,
        ..Targets::default()
    }
}

pub(crate) fn find_launch_action<'a>(arguments: impl Iterator<Item = &'a str>) -> bool {
    find_syntax(arguments).launches
}

pub(super) fn find_metadata_listing(arguments: &[String]) -> bool {
    find_syntax(arguments.iter().map(String::as_str)).listing
}

struct FindSyntax<'a> {
    starts: Vec<&'a str>,
    listing: bool,
    launches: bool,
}

fn find_syntax<'a>(arguments: impl Iterator<Item = &'a str>) -> FindSyntax<'a> {
    const NULLARY: &str = "! ( ) , -a -and -o -or -not -print -print0 -prune -empty -true -false -depth \
        -xdev -mount -quit -nouser -nogroup -readable -writable -executable -ls -noleaf -daystart \
        -nowarn -warn";
    const VALUED: &str = "-name -iname -path -ipath -wholename -iwholename -regex -iregex -lname -ilname \
        -type -maxdepth -mindepth -size -mtime -mmin -atime -amin -ctime -cmin -Btime -Bmin -perm \
        -user -group -uid -gid -links -inum -regextype -fstype -printf -flags";
    let mut complete = true;
    let mut launches = false;
    let mut rest = arguments.peekable();
    while let Some(argument) = rest.next_if(|a| {
        *a == "--"
            || (a.len() > 1
                && a.starts_with('-')
                && a[1..].bytes().all(|b| b"EHLPXdsx".contains(&b)))
    }) {
        complete &= !argument.contains(['H', 'L']);
    }
    let mut starts = Vec::new();
    while let Some(start) =
        rest.next_if(|a| !a.starts_with('-') && !["!", "(", ")", ","].contains(a))
    {
        starts.push(start);
    }
    let listed = |list: &str, argument: &str| list.split_whitespace().any(|p| p == argument);
    while let Some(argument) = rest.next() {
        if listed(VALUED, argument) {
            complete &= rest.next().is_some();
        } else {
            launches |= matches!(argument, "-exec" | "-execdir" | "-ok" | "-okdir");
            complete &= listed(NULLARY, argument);
        }
    }
    if starts.is_empty() {
        starts.push(".");
    }
    FindSyntax {
        starts,
        listing: complete,
        launches,
    }
}

// mkdir's missing parents stay below its resolved operand. Modes are unmodeled.
fn mkdir_argv(arguments: &[String], cwd: &Path) -> Targets {
    let mut items = Vec::new();
    let mut options = true;
    let mut terminated = false;
    let mut complete = cfg!(any(unix, windows));
    for argument in arguments {
        if options && argument == "--" {
            options = false;
            terminated = true;
        } else if options && argument.starts_with('-') && argument != "-" {
            complete &= portable_flags(argument, "p");
        } else {
            complete &= terminated || !argument.starts_with('-') || argument == "-";
            options = false;
            complete &= !Path::new(argument)
                .components()
                .any(|c| c == std::path::Component::ParentDir);
            items.push(Target {
                action: "write",
                role: "destination",
                path: super::join_operand(cwd, argument, &mut complete),
                recursive: false,
                descendants: Descendants::All,
                follow: true,
            });
        }
    }
    complete &= !items.is_empty();
    Targets {
        items,
        complete,
        ..Targets::default()
    }
}

fn portable_flags(argument: &str, flags: &str) -> bool {
    !argument.starts_with("--")
        && argument[1..]
            .bytes()
            .all(|flag| flags.as_bytes().contains(&flag))
}

fn resources(
    action: &str,
    sources: &[String],
    destination: Option<&str>,
    recursive: bool,
    no_directory: bool,
    forced_copy: bool,
    cwd: &Path,
) -> Targets {
    let mut result = Targets {
        items: vec![],
        complete: cfg!(any(unix, windows)),
        ..Targets::default()
    };
    let destination = destination.map(|p| super::join_operand(cwd, p, &mut result.complete));
    let directory = destination
        .as_ref()
        .is_some_and(|p| !no_directory && fs::metadata(p).is_ok_and(|m| m.is_dir()));
    if ["copy", "move"].contains(&action)
        && (sources.is_empty() || (sources.len() > 1 && !directory))
    {
        result.complete = false;
    }
    for source in sources {
        let source = super::join_operand(cwd, source, &mut result.complete);
        let remove = ["remove", "move"].contains(&action);
        let metadata = if remove {
            fs::symlink_metadata(&source)
        } else {
            fs::metadata(&source)
        };
        let directory_source = metadata.as_ref().is_ok_and(std::fs::Metadata::is_dir);
        let footprint = recursive || (action == "move" && directory_source);
        result.items.push(Target {
            action: if remove { "remove" } else { "read" },
            role: "source",
            path: source.clone(),
            recursive: footprint,
            // A read reaches only entries that exist; removal and moves also
            // cover protected names their footprint could hold.
            descendants: if action == "read" {
                Descendants::Present
            } else {
                Descendants::All
            },
            follow: !remove,
        });
        // A recursive copy can follow links below the root. Proving that graph
        // would require traversal; ordinary hooks retain it as unknown.
        if action == "copy" && (recursive || directory_source) {
            result.complete = false;
        }
        if source.to_string_lossy().ends_with('/')
            && metadata.as_ref().is_ok_and(|m| m.file_type().is_symlink())
        {
            result.complete = false;
        }
        if let Some(destination) = &destination {
            let effective = if directory {
                if let Some(name) = source.file_name() {
                    destination.join(name)
                } else {
                    result.complete = false;
                    destination.clone()
                }
            } else {
                destination.clone()
            };
            if (action == "move" || forced_copy) && fs::symlink_metadata(&effective).is_ok() {
                let subtree = fs::symlink_metadata(&effective).is_ok_and(|m| m.is_dir());
                result.items.push(Target {
                    action: "remove",
                    role: "replacement",
                    path: effective.clone(),
                    recursive: subtree,
                    descendants: Descendants::All,
                    follow: false,
                });
            }
            result.items.push(Target {
                action: "write",
                role: "destination",
                path: effective,
                recursive: footprint,
                descendants: Descendants::All,
                follow: action != "move",
            });
        }
    }
    if action == "write" {
        if let Some(destination) = destination {
            result.items.push(Target {
                action: "write",
                role: "destination",
                path: destination,
                recursive: false,
                descendants: Descendants::All,
                follow: true,
            });
        } else {
            result.complete = false;
        }
    }
    result
}
