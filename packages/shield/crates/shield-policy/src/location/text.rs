//! File footprints for fixed text filters: the files they read, and for sed the
//! files it edits in place or names in its script. Program effects remain
//! explicitly bounded.
use super::{Descendants, Target, Targets};
mod base64;
mod jq;
use std::{fs, path::Path};

/// A recognized filter invocation.
#[derive(Default)]
struct Parsed {
    operands: Vec<String>,
    /// Files bound by jq options. A filename of `-` is literal here.
    data_files: Vec<String>,
    /// The file jq reads its program from. Its contents need `cwd` to be
    /// checked, so a pure parse leaves them to [`program_reads_only_input`].
    program_file: Option<String>,
    /// The backup suffix when sed edits its operands in place; empty for none.
    in_place: Option<String>,
    /// Files a sed script writes (`w`, `W`, the `w` flag) or reads (`r`, `R`).
    writes: Vec<String>,
    reads: Vec<String>,
    /// The sed program, as the reading took it.
    script: Option<String>,
    sed_expressions: bool,
    /// The position of a sed `-i` followed by a separate word.
    separate_suffix: Option<usize>,
    /// BSD sed's reading of `-i WORD`, with WORD as the backup suffix, whose
    /// footprint joins this GNU reading's.
    alternative: Option<Box<Parsed>>,
    complete: bool,
    /// Base64's complete file footprint may use stdin and/or stdout instead.
    stream: bool,
}

impl Parsed {
    fn set_sed_script(&mut self, script: String) {
        if !script.is_empty() {
            if let Some(files) = sed(&script) {
                self.writes = files.writes;
                self.reads = files.reads;
            } else {
                self.complete = false;
            }
        }
        self.script = Some(script);
    }

    fn read_only(&self) -> bool {
        self.complete
            && self.in_place.is_none()
            && self.writes.is_empty()
            && (self.reads.is_empty() || self.stream)
    }
    /// Each named file with whether the filter writes it, operands first,
    /// then the files only the alternative reading names.
    fn files(&self) -> Vec<(bool, String)> {
        let mut files = Vec::new();
        for (write, _, path) in self.entries(&|_| false) {
            if !files.contains(&(write, path.clone())) {
                files.push((write, path));
            }
        }
        files
    }

    /// Each named file with whether the filter writes it and whether that
    /// access follows a symbolic link at the name. An in-place edit renames
    /// its output, and the backup of its input, over the name, replacing a
    /// link there instead of writing through it; reads and script writes
    /// open the name and follow it.
    fn entries(&self, missing: &dyn Fn(&str) -> bool) -> Vec<(bool, bool, String)> {
        let mut files = Vec::new();
        for input in self.input_files(missing) {
            files.push((false, true, input.clone()));
            if let Some(suffix) = &self.in_place {
                files.push((true, false, input.clone()));
                if !suffix.is_empty() {
                    files.push((true, false, format!("{input}{suffix}")));
                }
            }
        }
        files.extend(self.reads.iter().map(|path| (false, true, path.clone())));
        files.extend(self.writes.iter().map(|path| (true, true, path.clone())));
        for file in self
            .alternative
            .iter()
            .flat_map(|other| other.entries(missing))
        {
            if !files.contains(&file) {
                files.push(file);
            }
        }
        files
    }

    /// Positional input files, then jq binding and program files. Only sed can edit in
    /// place. It can skip a missing operand if it writes no `w` file or backup
    /// that a later operand could name. In that case it only renames output
    /// onto existing inputs, so a missing input is reported, not edited.
    fn input_files(&self, missing: &dyn Fn(&str) -> bool) -> Vec<&String> {
        let creates_nothing = self.creates_nothing();
        self.operands
            .iter()
            .filter(|operand| operand.as_str() != "-")
            .filter(|operand| !creates_nothing || !missing(operand))
            .chain(&self.data_files)
            .chain(&self.program_file)
            .collect()
    }

    fn creates_nothing(&self) -> bool {
        self.writes.is_empty() && self.in_place.as_deref().is_some_and(str::is_empty)
    }

    /// Whether `operand` is an input only of this GNU reading, while BSD's
    /// reading of the same words takes it as its script or an option. GNU
    /// edits it with an empty script and creates nothing, so it rewrites an
    /// existing file unchanged and skips a missing one.
    fn phantom(&self, operand: &str) -> bool {
        self.creates_nothing()
            && self.script.as_deref().is_none_or(str::is_empty)
            && self
                .alternative
                .as_ref()
                .is_some_and(|bsd| !bsd.operands.iter().any(|input| input == operand))
    }

    /// Every input file either reading edits or reads.
    fn inputs(&self, missing: &dyn Fn(&str) -> bool) -> Vec<&String> {
        let mut inputs = self.input_files(missing);
        if let Some(other) = &self.alternative {
            inputs.extend(other.input_files(missing));
        }
        inputs
    }
}

/// The filter's footprint at `cwd`. When `alone`, the request runs no other
/// operation that could create a file first, so an in-place input that is
/// certainly absent names no target. Otherwise, as for any other lstat
/// failure or a present non-regular input, the footprint is incomplete. A
/// missing phantom input, one that only GNU sed edits while BSD sed reads it
/// as its script, is also absent when `absences_hold`: outside a loop, when no
/// earlier operation changed the tree, as after `cd`, or each one that did was
/// an edit in place that creates nothing.
/// Read-only filters retain missing operands as read targets: the shared path
/// resolver still checks their ancestors, links, read roots and exclusions.
/// This requires that no earlier shell operation could create the input
/// (`stable`, or `alone`). `nl` opens a directory operand itself and reads no
/// entry, so that operand is a plain read of the directory. A jq program file
/// is read here and checked like an inline program.
pub(super) fn collect(
    executable: &str,
    arguments: &[String],
    cwd: &Path,
    alone: bool,
    stable: bool,
    absences_hold: bool,
) -> Option<Targets> {
    let parsed = parse_inputs(executable, arguments)?;
    let mut complete = parsed.complete
        && program_reads_only_input(&parsed, cwd, alone || stable)
        && parsed
            .files()
            .iter()
            .all(|(_, path)| super::native_operand(Path::new(path)));
    let missing = |operand: &str| {
        (alone || absences_hold && parsed.phantom(operand))
            && fs::symlink_metadata(cwd.join(operand))
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    };
    let reads_directories = Path::new(executable)
        .file_name()
        .is_some_and(|leaf| leaf == "nl");
    let is_diff = Path::new(executable).file_name() == Some("diff".as_ref());
    let mut directory_operands = Vec::new();
    let mut unavailable = Vec::new();
    for operand in parsed.inputs(&missing) {
        let path = cwd.join(operand);
        let metadata = fs::metadata(&path);
        if is_diff && metadata.as_ref().is_ok_and(fs::Metadata::is_dir) {
            directory_operands.push(path.clone());
        }
        let Some(code) = input_issue(&metadata, reads_directories) else {
            continue;
        };
        let read_only = parsed.read_only();
        complete &= code == "not_found" && (alone || stable) && read_only;
        // A missing input an edit could create first stays unverified even
        // when nothing else in the request runs.
        let code = match code {
            "not_found" if !read_only => "edit_input_absent",
            code => code,
        };
        unavailable.push((path, code));
    }
    let items = parsed
        .entries(&missing)
        .into_iter()
        .map(|(write, follow, path)| {
            let path = cwd.join(path);
            Target {
                action: if write { "write" } else { "read" },
                role: if write { "destination" } else { "source" },
                // Directory comparisons can read children even without -r.
                recursive: directory_operands.contains(&path),
                path,
                descendants: Descendants::All,
                follow,
            }
        })
        .collect();
    Some(Targets {
        items,
        complete,
        reads_input: parsed.stream,
        exhaustive_actions: parsed.stream,
        unavailable,
        ..Targets::default()
    })
}

fn input_issue(
    metadata: &std::io::Result<fs::Metadata>,
    reads_directories: bool,
) -> Option<&'static str> {
    match super::targets::metadata_issue(metadata) {
        None if !reads_directories && metadata.as_ref().is_ok_and(fs::Metadata::is_dir) => {
            Some("directory")
        }
        issue => issue,
    }
}

/// The filter without the null device among diff's inputs. That device is
/// empty and names no file to protect; every other operand keeps its checks.
fn parse_inputs(executable: &str, arguments: &[String]) -> Option<Parsed> {
    let mut parsed = parse(executable, arguments)?;
    if Path::new(executable).file_name() == Some("diff".as_ref()) {
        parsed
            .operands
            .retain(|operand| operand != NULL_DEVICE || !null_device());
    }
    Some(parsed)
}

const NULL_DEVICE: &str = "/dev/null";

/// Whether `/dev/null` is a device itself, not a file or link in its place.
fn null_device() -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        fs::symlink_metadata(NULL_DEVICE)
            .is_ok_and(|metadata| metadata.file_type().is_char_device())
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Whether a jq program file, if any, holds a program the inline analysis
/// accepts. An earlier operation in the request could rewrite the file unless
/// `stable`. Like every file observation here, this describes the file when
/// Shield decides the request, not when jq opens it.
fn program_reads_only_input(parsed: &Parsed, cwd: &Path, stable: bool) -> bool {
    parsed.program_file.as_ref().is_none_or(|file| {
        stable
            && cwd
                .join(file)
                .canonicalize()
                .ok()
                .and_then(|path| {
                    crate::git_file::read(&path, jq::MAX_SOURCE_BYTES as u64, |_| true)
                })
                .is_some_and(|source| jq(&source))
    })
}

/// Read-only sources for the shell's fallback to file policy.
pub(crate) fn read_sources(
    executable: &str,
    arguments: &[String],
    cwd: &Path,
    stable: bool,
) -> Option<Vec<String>> {
    let parsed = parse_inputs(executable, arguments)?;
    if !parsed.read_only() || !program_reads_only_input(&parsed, cwd, stable) {
        return None;
    }
    // A generic file request does not enforce the input type and stable
    // absence checks that the jq argv model uses when options name files.
    if (parsed.program_file.is_some() || !parsed.data_files.is_empty())
        && parsed.input_files(&|_| false).into_iter().any(|input| {
            let path = Path::new(input);
            !super::native_operand(path)
                || input_issue(&fs::metadata(cwd.join(path)), false)
                    .is_some_and(|code| code != "not_found" || !stable)
        })
    {
        return None;
    }
    let sources: Vec<_> = parsed.files().into_iter().map(|(_, path)| path).collect();
    (!sources.is_empty()).then_some(sources)
}

/// Whether the filter is a modeled sed edit in place that keeps no backup and
/// writes no `w` file in either reading. It renames regular files only over
/// inputs that exist, so it creates no name and no link.
pub(crate) fn creates_no_names(executable: &str, arguments: &[String]) -> bool {
    parse(executable, arguments).is_some_and(|parsed| {
        parsed.complete
            && parsed.creates_nothing()
            && parsed
                .alternative
                .as_deref()
                .is_none_or(Parsed::creates_nothing)
    })
}

/// Whether the filter has modeled read-only effects.
pub(super) fn read_only(executable: &str, arguments: &[String]) -> bool {
    parse(executable, arguments).is_some_and(|parsed| parsed.read_only())
}

/// Every file a modeled filter names, with whether it writes it; None when its
/// form is not modeled.
pub(super) fn files(executable: &str, arguments: &[String]) -> Option<Vec<(bool, String)>> {
    parse(executable, arguments)
        .filter(|parsed| parsed.complete)
        .map(|parsed| parsed.files())
}

/// A recognized sed in-place option.
enum InPlace {
    /// The backup suffix; empty for no backup.
    Suffix(String),
    /// A suffix using GNU's `*` form or holding NUL.
    Unmodeled,
}

/// sed's in-place option: `-i`, `-iSUFFIX`, `--in-place` or
/// `--in-place=SUFFIX`. This is GNU's reading of `-i WORD`, where WORD, even
/// an empty one, is the script; [`parse`] adds BSD's, where WORD is the backup
/// suffix.
fn in_place(argument: &str) -> Option<InPlace> {
    let suffix = if argument == "-i" {
        String::new()
    } else if let Some(suffix) = argument
        .strip_prefix("--in-place=")
        .or_else(|| argument.strip_prefix("-i"))
    {
        suffix.to_owned()
    } else if argument == "--in-place" {
        String::new()
    } else {
        return None;
    };
    // Without `*`, both seds append the suffix to the input's name as written,
    // so a `/` in it only names a path below that name.
    Some(if suffix.contains(['*', '\0']) {
        InPlace::Unmodeled
    } else {
        InPlace::Suffix(suffix)
    })
}

/// Both readings of sed's `-i WORD`. GNU sed takes WORD as the script, so an
/// empty WORD is an empty script and every later word an edited file; BSD sed
/// takes WORD as the backup suffix, like GNU's `-iWORD` (no backup when WORD is
/// empty), and the next word as the script. The footprint is their union and
/// complete only when both are. A BSD reading without input files refuses
/// before reading input, so only a script that can open files for writing
/// (`w`) at compile time can affect anything; a script outside the model counts
/// as possibly writing when it contains a `w`.
fn parse(executable: &str, arguments: &[String]) -> Option<Parsed> {
    let mut parsed = parse_reading(executable, arguments, false)?;
    let Some(at) = parsed.separate_suffix else {
        return Some(parsed);
    };
    let mut joined = arguments.to_vec();
    let suffix = joined.remove(at + 1);
    joined[at] = format!("--in-place={suffix}");
    let bsd = parse_reading(executable, &joined, false)?;
    if suffix.is_empty() && bsd.sed_expressions && bsd.complete {
        // GNU can permute options past the empty operand, giving the same
        // footprint as BSD. If GNU stops at that operand (POSIXLY_CORRECT),
        // the remaining words are literal input names, including `-e`.
        parsed = parse_reading(executable, arguments, true)?;
    }
    let inert = bsd.operands.is_empty()
        && bsd.script.as_deref().is_none_or(|script| {
            sed(script).map_or(!script.contains('w'), |files| files.writes.is_empty())
        });
    if !inert {
        parsed.complete &= bsd.complete && bsd.separate_suffix.is_none();
        parsed.alternative = Some(Box::new(bsd));
    }
    Some(parsed)
}

fn parse_reading(
    executable: &str,
    arguments: &[String],
    stop_at_empty_suffix: bool,
) -> Option<Parsed> {
    let path = Path::new(executable);
    let leaf = path.file_name()?.to_str()?;
    if executable != leaf && ![Path::new("/bin"), Path::new("/usr/bin")].contains(&path.parent()?) {
        return None;
    }
    if leaf == "base64" {
        return Some(base64::parse(arguments));
    }
    if leaf == "jq" {
        return Some(jq::parse(arguments));
    }
    let grammar = match leaf {
        "sed" => ("nEru", "", "", 256),
        "awk" => ("", "F", "", 256),
        "sort" => ("bdfghiMnrRsuV", "kt", "", 256),
        "uniq" => ("cdiu", "fs", "", 1),
        "cut" => ("ns", "bcfd", "", 256),
        "diff" => (
            "abBiqsuw",
            "U",
            "--text --brief --report-identical-files --ignore-case --ignore-all-space --ignore-space-change --ignore-blank-lines --unified",
            2,
        ),
        "cmp" => ("bcls", "", "--print-bytes --verbose --quiet --silent", 2),
        "nl" => ("p", "bdfhinsvw", "", 1),
        "comm" => ("123i", "", "", 2),
        "paste" => ("s", "d", "", 256),
        "column" => ("tx", "sco", "", 256),
        // Pagers are not fixed filters: helpers and interactive commands can
        // start subprocesses or access other files, even with readable operands.
        _ => return None,
    };
    Some(parse_arguments(
        leaf,
        arguments,
        stop_at_empty_suffix,
        grammar,
    ))
}

fn parse_arguments(
    leaf: &str,
    arguments: &[String],
    stop_at_empty_suffix: bool,
    (flags, values, long, max): (&str, &str, &str, usize),
) -> Parsed {
    let program = matches!(leaf, "sed" | "awk");
    let total = arguments.len();
    let mut arguments = arguments.iter().peekable();
    let mut parsed = Parsed {
        complete: cfg!(any(unix, windows)),
        ..Parsed::default()
    };
    let mut options = true;
    let mut literal = false;
    let mut script = !program;
    let mut sed_expressions = Vec::new();
    while let Some(argument) = arguments.next() {
        let at = total - arguments.len() - 1;
        if options && leaf == "sed" && argument == "-i" && arguments.peek().is_some() {
            // Only one ambiguous suffix is modeled.
            parsed.complete &= parsed.separate_suffix.is_none();
            parsed.separate_suffix.get_or_insert(at);
        }
        if options
            && stop_at_empty_suffix
            && argument.is_empty()
            && parsed
                .separate_suffix
                .is_some_and(|suffix| suffix + 1 == at)
        {
            // An empty input name cannot open a file. Without prior `-e`, it
            // is an empty positional script instead.
            script = true;
            options = false;
            literal = true;
        } else if !literal && argument == "--" {
            parsed.complete &= options || sed_expressions.is_empty();
            options = false;
            literal = true;
        } else if options
            && leaf == "sed"
            && let Some(option) = in_place(argument)
        {
            parsed.in_place = Some(match option {
                InPlace::Suffix(suffix) => suffix,
                InPlace::Unmodeled => {
                    parsed.complete = false;
                    String::new()
                }
            });
        } else if options
            && leaf == "sed"
            && let Some(attached) = argument.strip_prefix("-e")
        {
            let expression = if attached.is_empty() {
                arguments.next().map(String::as_str)
            } else {
                Some(attached)
            };
            if let Some(expression) = expression {
                sed_expressions.push(expression);
                script = true;
            } else {
                parsed.complete = false;
            }
        } else if options && argument.starts_with('-') && argument != "-" {
            parsed.complete &= option(argument, flags, values, long, &mut arguments);
        } else if !script {
            match leaf {
                "sed" => parsed.set_sed_script(argument.clone()),
                "awk" => parsed.complete &= awk(argument),
                _ => parsed.complete = false,
            }
            script = true;
            options = false;
        } else {
            parsed.complete &= literal || !argument.starts_with('-') || argument == "-";
            parsed.operands.push(argument.clone());
            options = false;
        }
    }
    if !sed_expressions.is_empty() {
        parsed.sed_expressions = true;
        parsed.set_sed_script(sed_expressions.join("\n"));
    }
    parsed.complete &= script
        && parsed.operands.len() <= max
        && !(parsed.in_place.is_some() && parsed.operands.iter().any(|o| o.as_str() == "-"));
    parsed
}

fn option<'a>(
    argument: &str,
    flags: &str,
    values: &str,
    long: &str,
    arguments: &mut impl Iterator<Item = &'a String>,
) -> bool {
    if argument.starts_with("--") {
        // The only valued long option in these fixed forms is diff's context.
        if argument == "--unified" && long.contains("--unified") {
            return true;
        }
        if let Some(count) = argument.strip_prefix("--unified=") {
            return long.contains("--unified") && digits(count);
        }
        return long.split_whitespace().any(|flag| flag == argument);
    }
    let mut short = argument.as_bytes()[1..].iter();
    while let Some(&flag) = short.next() {
        if values.as_bytes().contains(&flag) {
            let value = if short.as_slice().is_empty() {
                arguments.next().map(String::as_str)
            } else {
                std::str::from_utf8(short.as_slice()).ok()
            };
            return value.is_some_and(|v| !v.is_empty());
        }
        if !flags.as_bytes().contains(&flag) {
            return false;
        }
    }
    true
}

fn digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
}

/// Files a sed script writes or reads by name.
#[derive(Default)]
struct SedFiles {
    writes: Vec<String>,
    reads: Vec<String>,
}

/// Most nested `{…}` blocks one sed script may open.
const MAX_SED_BLOCK_DEPTH: usize = 32;

/// Scripts of `p`, `d`, `n`, `N`, `s`, `y`, `w`, `W`, `r` and `R` commands and
/// `{…}` blocks, each with an optional numeric or slash-delimited regex
/// address/range, and the files they name. `e`, the `e` flag, empty blocks and
/// unbalanced braces are not modeled.
fn sed(script: &str) -> Option<SedFiles> {
    let mut files = SedFiles::default();
    let mut rest = script;
    let mut depth = 0usize;
    let mut empty = true;
    loop {
        rest = rest.trim_start_matches([' ', '\t', '\n', ';']);
        if rest.is_empty() {
            return (depth == 0 && !empty).then_some(files);
        }
        let after = if let Some(after) = rest.strip_prefix('}') {
            if depth == 0 || empty {
                return None;
            }
            depth -= 1;
            after
        } else {
            let tail = sed_addresses(rest)?;
            let mut chars = tail.chars();
            match chars.next()? {
                '{' => {
                    if depth >= MAX_SED_BLOCK_DEPTH {
                        return None;
                    }
                    depth += 1;
                    empty = true;
                    rest = chars.as_str();
                    continue;
                }
                'p' | 'd' | 'n' | 'N' => chars.as_str(),
                'y' => sed_replacement(chars.as_str(), false)?,
                's' => {
                    let after = sed_replacement(chars.as_str(), true)?;
                    match after.strip_prefix('w') {
                        Some(name) => sed_file(name, &mut files.writes)?,
                        None => after,
                    }
                }
                'w' | 'W' => sed_file(chars.as_str(), &mut files.writes)?,
                'r' | 'R' => sed_file(chars.as_str(), &mut files.reads)?,
                _ => return None,
            }
        };
        let after = after.trim_start_matches([' ', '\t']);
        if !(after.is_empty() || after.starts_with([';', '\n', '}'])) {
            return None;
        }
        rest = after;
        empty = false;
    }
}

/// Addresses only select lines; they never add a file or process effect.
/// A regex is scanned as data, so embedded command letters and escaped slashes
/// cannot be mistaken for the command that follows it.
fn sed_addresses(text: &str) -> Option<&str> {
    fn address(text: &str) -> Option<&str> {
        if let Some(tail) = text.strip_prefix('$') {
            return Some(tail);
        }
        if let Some(regex) = text.strip_prefix('/') {
            let mut escaped = false;
            for (index, c) in regex.char_indices() {
                if c == '\n' {
                    return None;
                }
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '/' {
                    return Some(regex[index + 1..].trim_start_matches(['I', 'M']));
                }
            }
            return None;
        }
        let end = text
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(text.len());
        (end > 0).then_some(&text[end..])
    }
    let addressed = text.starts_with(['/', '$']) || text.starts_with(|c: char| c.is_ascii_digit());
    if !addressed {
        return Some(text);
    }
    let mut tail = address(text)?.trim_start_matches([' ', '\t']);
    if let Some(second) = tail.strip_prefix(',') {
        tail = address(second.trim_start_matches([' ', '\t']))?.trim_start_matches([' ', '\t']);
    }
    Some(
        tail.strip_prefix('!')
            .unwrap_or(tail)
            .trim_start_matches([' ', '\t']),
    )
}

/// A file name runs to the end of the line, `;` included, as sed reads it.
/// The standard streams are not files.
fn sed_file<'a>(text: &'a str, files: &mut Vec<String>) -> Option<&'a str> {
    let text = text.trim_start_matches([' ', '\t']);
    let (name, after) = text.split_at(text.find('\n').unwrap_or(text.len()));
    if name.is_empty() {
        return None;
    }
    if !["/dev/stdout", "/dev/stderr"].contains(&name) {
        files.push(name.to_owned());
    }
    Some(after)
}

/// The text after an `s` or `y` command's three delimiters and, for `s`, its
/// global, print, occurrence, case and multiline flags.
fn sed_replacement(text: &str, flags: bool) -> Option<&str> {
    let mut chars = text.char_indices();
    let (_, delimiter) = chars.next()?;
    // A letter, digit or separator as delimiter would make flags ambiguous.
    if delimiter.is_ascii_alphanumeric()
        || delimiter.is_whitespace()
        || ['\\', ';', '{', '}'].contains(&delimiter)
    {
        return None;
    }
    let mut delimiters = 0;
    let mut escaped = false;
    let mut end = None;
    for (index, c) in chars {
        if c == '\n' {
            return None;
        }
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == delimiter {
            delimiters += 1;
            if delimiters == 2 {
                end = Some(index + c.len_utf8());
                break;
            }
        }
    }
    let rest = &text[end?..];
    if !flags {
        return Some(rest);
    }
    let length = rest
        .find(|c: char| !(c.is_ascii_digit() || "gpiImM".contains(c)))
        .unwrap_or(rest.len());
    Some(&rest[length..])
}

fn awk(script: &str) -> bool {
    let Some(body) = script
        .trim()
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
    else {
        return false;
    };
    let Some(fields) = body
        .trim()
        .strip_prefix("print")
        .filter(|s| s.starts_with(char::is_whitespace))
    else {
        return false;
    };
    fields
        .split(',')
        .all(|field| field.trim().strip_prefix('$').is_some_and(digits))
}

fn jq(script: &str) -> bool {
    if jq::read_only(script) {
        return true;
    }
    script.split('|').all(|part| {
        let part = part.trim();
        matches!(
            part,
            "keys"
                | "keys_unsorted"
                | "length"
                | "type"
                | "sort"
                | "unique"
                | "values"
                | "tostring"
        ) || jq_path(part)
    })
}

fn jq_path(value: &str) -> bool {
    let Some(mut rest) = value.strip_prefix('.') else {
        return false;
    };
    if rest.is_empty() {
        return true;
    }
    loop {
        if let Some(bracket) = rest.strip_prefix('[') {
            let Some((key, tail)) = bracket.split_once(']') else {
                return false;
            };
            let quoted = key.strip_prefix('"').and_then(|s| s.strip_suffix('"'));
            if !(key.is_empty()
                || digits(key)
                || quoted.is_some_and(|s| {
                    !s.is_empty()
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
                }))
            {
                return false;
            }
            rest = tail;
        } else {
            if !rest.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
                return false;
            }
            rest = rest.trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '_');
        }
        if rest.is_empty() {
            return true;
        }
        if let Some(tail) = rest.strip_prefix('.') {
            rest = tail;
            if rest.is_empty() {
                return false;
            }
        } else if !rest.starts_with('[') {
            return false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The footprint when earlier shell operations may have changed the tree,
    /// so only `alone` can make a missing input absent.
    fn collect(executable: &str, arguments: &[String], cwd: &Path, alone: bool) -> Option<Targets> {
        super::collect(executable, arguments, cwd, alone, false, false)
    }

    #[test]
    fn missing_filter_inputs_require_a_standalone_or_stable_request() {
        let root = assert_fs::TempDir::new().unwrap();
        let arguments = vec!["missing.txt".into()];
        assert!(
            collect("sort", &arguments, root.path(), true)
                .unwrap()
                .complete
        );
        assert!(
            !collect("sort", &arguments, root.path(), false)
                .unwrap()
                .complete
        );
        let stable = super::collect("sort", &arguments, root.path(), false, true, false).unwrap();
        assert!(stable.complete);
        assert_eq!(stable.items[0].path, root.path().join("missing.txt"));
        // Earlier edits in place keep absences, but a read-only filter still
        // needs `stable`.
        assert!(
            !super::collect("sort", &arguments, root.path(), false, false, true)
                .unwrap()
                .complete
        );
        // A missing in-place input still needs a standalone request.
        let edit = vec!["-i".into(), "s/a/b/".into(), "missing.txt".into()];
        assert!(
            !super::collect("sed", &edit, root.path(), false, true, true)
                .unwrap()
                .complete
        );
        std::fs::write(root.path().join("missing.txt"), "Acme").unwrap();
        assert!(
            collect("sort", &arguments, root.path(), false)
                .unwrap()
                .complete
        );
    }

    #[test]
    fn fixed_programs_admit_reads_and_reject_file_helpers_and_environment_access() {
        for script in [
            "p",
            "1,200p",
            "200,$p",
            "$p",
            "s/acme/example/",
            "s|/acme|/example|g",
            "1,5s/a/b/2p",
            "s/(\"[^\"]*(key|token)[^\"]*\"\\s*:\\s*\")[^\"]+/\\1<redacted>/Ig",
            "s/a\\/b/c/; 3d; y/abc/xyz/",
            "s/;/,/g\n$p",
            "s/a/b/w /dev/stdout",
            "/acme/p",
            "/^  rabbitmq:/,/^  redis:/p",
            "/path\\/name/,200!p",
            "1,/end/Id",
        ] {
            let files = sed(script).unwrap_or_else(|| panic!("{script}"));
            assert!(
                files.writes.is_empty() && files.reads.is_empty(),
                "{script}"
            );
        }
        // Scripts name the files they write or read, to the end of the line.
        for (script, writes, reads) in [
            ("w output", vec!["output"], vec![]),
            ("s/a/b/gw out; p", vec!["out; p"], vec![]),
            (
                "1r notes.txt\n$W tail.txt",
                vec!["tail.txt"],
                vec!["notes.txt"],
            ),
            ("s/a/b/w one\ns/c/d/w two", vec!["one", "two"], vec![]),
            ("/start/,/end/w out", vec!["out"], vec![]),
            ("/start/r notes.txt", vec![], vec!["notes.txt"]),
        ] {
            let files = sed(script).unwrap_or_else(|| panic!("{script}"));
            assert_eq!(files.writes, writes, "{script}");
            assert_eq!(files.reads, reads, "{script}");
        }
        for script in [
            "",
            "1,2p; e id",
            "1,2p\ne id",
            "s/a/b/e",
            "s/a/b/ew out",
            "w",
            "s/a/b",
            "s/a\nb/c/",
            "sgagbg",
            "s a b ",
            "y/a/b/g",
            "/acme/e id",
            "/acme/s/a/b/e",
            "/acme/p; e id",
            "/unclosed p",
            "/a/,p",
            "/a\nb/p",
            "1,2,3p",
        ] {
            assert!(sed(script).is_none(), "{script}");
        }
    }

    #[test]
    fn sed_blocks_and_next_line_commands_collect_files_and_reject_unsafe_forms() {
        let max_depth = format!(
            "{}p{}",
            "{".repeat(MAX_SED_BLOCK_DEPTH),
            "}".repeat(MAX_SED_BLOCK_DEPTH)
        );
        for script in [
            "n",
            "N; s/a/b/",
            "1{p}",
            "{n;s/a/b/;}",
            "/^name = \"acme\"$/{n;s/^version = \"1.0.0\"$/version = \"1.0.1\"/;}",
            "1,5!{/a/{N;s/x/y/}}",
            "1{\n  n\n  s/a/b/\n}; $p",
            "1{s/a/b/w /dev/stdout\n}",
            max_depth.as_str(),
        ] {
            let files = sed(script).unwrap_or_else(|| panic!("{script}"));
            assert!(
                files.writes.is_empty() && files.reads.is_empty(),
                "{script}"
            );
        }
        for (script, writes, reads) in [
            (
                "/start/{r head.txt\nw out.txt\n}",
                vec!["out.txt"],
                vec!["head.txt"],
            ),
            (
                "1{/a/{R extra.txt\nW part.txt\ns/x/y/gw sub.txt\n}}",
                vec!["part.txt", "sub.txt"],
                vec!["extra.txt"],
            ),
        ] {
            let files = sed(script).unwrap_or_else(|| panic!("{script}"));
            assert_eq!(files.writes, writes, "{script}");
            assert_eq!(files.reads, reads, "{script}");
        }
        let too_deep = format!(
            "{}p{}",
            "{".repeat(MAX_SED_BLOCK_DEPTH + 1),
            "}".repeat(MAX_SED_BLOCK_DEPTH + 1)
        );
        for script in [
            "{}",
            "1{ ; }",
            "1{p;{}}",
            "1{p",
            "1{p}}",
            "p}",
            "1{p;2}",
            "1}",
            "}",
            "1{e id}",
            "1{s/a/b/e}",
            "1{/a/{e id}}",
            "1{w out}",
            "1{p}p",
            too_deep.as_str(),
        ] {
            assert!(sed(script).is_none(), "{script}");
        }
    }

    #[test]
    fn sed_in_place_edits_write_each_input_and_its_backup() {
        let arguments = |words: &[&str]| words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
        // In-place edits write each input, plus its backup when a suffix is given.
        for (words, written) in [
            (vec!["-i", "s/a/b/", "a.txt"], vec!["a.txt"]),
            // GNU reads the empty word as the script and edits `s/a/b/` too.
            (vec!["-i", "", "s/a/b/", "a.txt"], vec!["s/a/b/", "a.txt"]),
            (
                vec!["-E", "-i.bak", "s/a/b/", "a.txt"],
                vec!["a.txt", "a.txt.bak"],
            ),
            (
                vec!["--in-place=~", "-n", "1p", "a.txt"],
                vec!["a.txt", "a.txt~"],
            ),
            (vec!["-n", "1w out.txt", "a.txt"], vec!["out.txt"]),
            // Without `*`, a suffix is appended to the name as written.
            (
                vec!["-i../x", "s/a/b/", "a.txt"],
                vec!["a.txt", "a.txt../x"],
            ),
        ] {
            let found = files("sed", &arguments(&words)).unwrap_or_else(|| panic!("{words:?}"));
            let writes: Vec<_> = found
                .iter()
                .filter(|(w, _)| *w)
                .map(|(_, p)| p.as_str())
                .collect();
            assert_eq!(writes, written, "{words:?}");
            assert!(!read_only("sed", &arguments(&words)), "{words:?}");
        }
        for words in [
            vec!["-i*.bak", "s/a/b/", "a.txt"],
            vec!["-i", "s/a/b/", "-"],
            vec!["-n", "1e id", "a.txt"],
        ] {
            assert!(files("sed", &arguments(&words)).is_none(), "{words:?}");
        }
        assert!(read_only("sed", &arguments(&["-n", "s/a/b/p", "a.txt"])));
    }

    #[test]
    fn sed_expression_options_collect_every_script_and_operand() {
        let arguments =
            |words: &[&str]| words.iter().map(|word| (*word).into()).collect::<Vec<_>>();
        let read = arguments(&["-n", "-e", "1p", "-e/start/,/end/p", "notes.txt"]);
        assert!(read_only("sed", &read));
        assert_eq!(files("sed", &read).unwrap(), [(false, "notes.txt".into())]);

        let named = arguments(&["-e", "1r extra.txt", "-e", "s/a/b/w out.txt", "notes.txt"]);
        assert_eq!(
            files("sed", &named).unwrap(),
            [
                (false, "notes.txt".into()),
                (false, "extra.txt".into()),
                (true, "out.txt".into()),
            ]
        );
        let block = arguments(&["-e", "1{", "-e", "p", "-e", "}", "notes.txt"]);
        assert!(read_only("sed", &block));
        assert_eq!(files("sed", &block).unwrap(), [(false, "notes.txt".into())]);
        for words in [
            &["-n", "-e"][..],
            &["-e", "p", "-e", "s/a/b/e", "notes.txt"],
            &["-e", "p", "-f", "program.sed", "notes.txt"],
            &["-e", "1{", "-e", "p", "notes.txt"],
            &["-e", "1{", "-e", "e id", "-e", "}", "notes.txt"],
            &["-e", "p", "notes.txt", "-e", "e id"],
        ] {
            assert!(files("sed", &arguments(words)).is_none(), "{words:?}");
        }
    }

    #[test]
    fn sed_bsd_empty_suffix_with_expressions_checks_both_input_readings() {
        let root = assert_fs::TempDir::new().unwrap();
        let recipe = ["-i", "", "-e", "1s#a#b#", "-e", "2s#c#d#", "notes.txt"].map(str::to_owned);
        let notes = root.path().join("notes.txt");
        std::fs::write(&notes, "a\nc\n").unwrap();
        let targets = collect("sed", &recipe, root.path(), true).unwrap();
        assert!(targets.complete);
        assert_eq!(
            targets
                .items
                .iter()
                .map(|item| (&item.path, item.action))
                .collect::<Vec<_>>(),
            [(&notes, "read"), (&notes, "write")]
        );

        // An ordered GNU option scan can open these literally as input files.
        let other = root.path().join("-e");
        std::fs::write(&other, "other\n").unwrap();
        let targets = collect("sed", &recipe, root.path(), true).unwrap();
        assert!(targets.complete);
        assert!(
            targets
                .items
                .iter()
                .any(|item| item.path == other && item.action == "write")
        );
        assert!(
            !collect("sed", &recipe, root.path(), false)
                .unwrap()
                .complete
        );
    }

    #[test]
    fn sed_in_place_with_a_separate_word_joins_gnu_and_bsd_readings() {
        let arguments = |words: &[&str]| words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
        for (words, written) in [
            // BSD reads `1p` as the suffix and `w /tmp/x` as the script.
            (
                vec!["-i", "1p", "w /tmp/x", "a.txt"],
                vec!["w /tmp/x", "a.txt", "a.txt1p", "/tmp/x"],
            ),
            (vec!["-i", "-n", "p", "a.txt"], vec!["a.txt", "a.txt-n"]),
            (
                vec!["-i", "--", "s/a/b/", "a.txt"],
                vec!["a.txt", "a.txt--"],
            ),
            // Without input files BSD sed refuses an in-place edit, and its
            // script cannot open a file for writing.
            (vec!["-i", "s/a/b/", "a.txt"], vec!["a.txt"]),
            // BSD takes `s/a/b/` as the suffix and `w out` as the script,
            // which opens `out` even without input files.
            (vec!["-i", "s/a/b/", "w out"], vec!["w out", "out"]),
        ] {
            let found = files("sed", &arguments(&words)).unwrap_or_else(|| panic!("{words:?}"));
            let writes: Vec<_> = found
                .iter()
                .filter(|(w, _)| *w)
                .map(|(_, p)| p.as_str())
                .collect();
            assert_eq!(writes, written, "{words:?}");
        }
        for words in [
            // GNU reads `.bak` as the script, which is not modeled.
            vec!["-i", ".bak", "s/a/b/", "a.txt"],
            // BSD reads `a.txt` as a script outside the model.
            vec!["-i", "s/a/b/", "a.txt", "b.txt"],
            vec!["-i", "x", "-i", "y", "p", "a.txt"],
        ] {
            assert!(files("sed", &arguments(&words)).is_none(), "{words:?}");
        }
        let root = assert_fs::TempDir::new().unwrap();
        std::fs::write(root.path().join("a.txt"), "a").unwrap();
        let request = arguments(&["-i", "1p", "w /tmp/x", "a.txt"]);
        // Another operation in the request could create GNU's missing input.
        let targets = collect("sed", &request, root.path(), false).unwrap();
        assert!(!targets.complete, "the GNU reading edits a missing file");
        // Alone, that input is reported, not edited; BSD's script write, edit
        // and backup remain.
        let targets = collect("sed", &request, root.path(), true).unwrap();
        assert_eq!(targets.complete, !cfg!(windows));
        let writes: Vec<_> = targets
            .items
            .iter()
            .filter(|t| t.action == "write")
            .map(|t| t.path.clone())
            .collect();
        assert_eq!(
            writes,
            [
                root.path().join("a.txt"),
                root.path().join("a.txt1p"),
                root.path().ancestors().last().unwrap().join("tmp/x"),
            ]
        );
        // Any other unusable input, such as a dangling link, stays incomplete.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("absent.txt", root.path().join("dangling.txt")).unwrap();
            let targets = collect(
                "sed",
                &arguments(&["-i", "", "s/a/b/", "dangling.txt"]),
                root.path(),
                true,
            )
            .unwrap();
            assert!(!targets.complete);
        }
    }

    #[test]
    fn a_bsd_style_sed_edit_writes_only_its_existing_input_unless_a_script_may_exist() {
        let arguments = |words: &[&str]| words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
        let root = assert_fs::TempDir::new().unwrap();
        let notes = root.path().join("notes.txt");
        std::fs::write(&notes, "a").unwrap();
        for words in [
            arguments(&["-i", "", "s/a/b/", "notes.txt"]),
            arguments(&["-i", "", "-e", "s/a/b/", "notes.txt"]),
        ] {
            // GNU's inputs `s/a/b/` and `-e` are absent, and stay absent when
            // the edit is alone or no other operation can have created them.
            for flags in [[true, false], [false, true]] {
                let [alone, held] = flags;
                let targets =
                    super::collect("sed", &words, root.path(), alone, false, held).unwrap();
                let entries: Vec<_> = targets
                    .items
                    .iter()
                    .map(|t| (t.action, t.path.clone()))
                    .collect();
                assert!(targets.complete, "{words:?} {flags:?}");
                assert_eq!(
                    entries,
                    [("read", notes.clone()), ("write", notes.clone())],
                    "{words:?} {flags:?}"
                );
            }
            // Another operation could have made one a link to read, such as a
            // later step of a loop whose body changes nothing before the edit.
            let targets = super::collect("sed", &words, root.path(), false, true, false).unwrap();
            assert!(!targets.complete, "{words:?}");
            assert!(
                targets
                    .unavailable
                    .iter()
                    .all(|(path, code)| *code == "edit_input_absent" && *path != notes),
                "{words:?}"
            );
        }
        // The edit's own missing input still needs a standalone request.
        let words = arguments(&["-i", "", "s/a/b/", "gone.txt"]);
        assert!(
            !super::collect("sed", &words, root.path(), false, true, true)
                .unwrap()
                .complete
        );
        // A phantom that exists is edited, and stays a checked target.
        std::fs::write(root.path().join("p"), "a").unwrap();
        let words = arguments(&["-i", "", "p", "notes.txt"]);
        let targets = super::collect("sed", &words, root.path(), false, true, false).unwrap();
        assert!(targets.complete);
        assert!(
            targets
                .items
                .iter()
                .any(|t| t.action == "write" && t.path == root.path().join("p"))
        );
    }

    #[test]
    fn missing_inputs_stay_unknown_when_the_edit_can_create_them() {
        let root = assert_fs::TempDir::new().unwrap();
        std::fs::write(root.path().join("a.txt"), "a").unwrap();
        std::fs::create_dir(root.path().join("b.txtx")).unwrap();
        let arguments = |words: &[&str]| words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
        for words in [
            // The `w` file is created first, then edited as an input, and its
            // backup lands outside the project.
            &["-ix/../../.zshrc", "w b.txt", "b.txt"][..],
            &["-i", "w b.txt", "b.txt"],
            // The first input's backup is the second input, then edited too.
            &["-i.bak", "s/a/b/", "a.txt", "a.txt.bak"],
        ] {
            let targets = collect("sed", &arguments(words), root.path(), true).unwrap();
            assert!(!targets.complete, "{words:?}");
        }
        // Without a backup or a `w` file, sed creates nothing a later input
        // could name, so a missing input is only reported. (`-i` before a
        // separate word would add BSD's reading, whose backup suffix is it.)
        let words = arguments(&["--in-place", "s/a/b/", "a.txt", "gone.txt"]);
        let targets = collect("sed", &words, root.path(), true).unwrap();
        assert!(targets.complete);
        assert!(targets.items.iter().all(|t| !t.path.ends_with("gone.txt")));
    }

    #[test]
    fn sed_in_place_with_an_empty_word_joins_gnu_and_bsd_readings() {
        let arguments = |words: &[&str]| words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
        // GNU reads `''` as an empty script and edits `p` as a file; BSD reads
        // it as no backup suffix and `p` as the script.
        let found = files("sed", &arguments(&["-n", "-i", "", "p", "notes.txt"])).unwrap();
        assert_eq!(
            found,
            [
                (false, "p".to_owned()),
                (true, "p".to_owned()),
                (false, "notes.txt".to_owned()),
                (true, "notes.txt".to_owned()),
            ]
        );
        // Without later input files the BSD reading refuses, leaving GNU's.
        let found = files("sed", &arguments(&["-i", "", "s/a/b/"])).unwrap();
        assert_eq!(
            found,
            [(false, "s/a/b/".to_owned()), (true, "s/a/b/".to_owned())]
        );
        // An empty script reads its input and names no other file.
        assert!(read_only("sed", &arguments(&["", "notes.txt"])));
    }

    #[cfg(unix)]
    #[test]
    fn sed_in_place_edits_replace_a_linked_input_and_backup_and_read_through_it() {
        let root = assert_fs::TempDir::new().unwrap();
        std::fs::write(root.path().join("target.txt"), "a").unwrap();
        std::os::unix::fs::symlink("target.txt", root.path().join("a.txt")).unwrap();
        let words: Vec<String> = ["-i.bak", "s/a/b/", "a.txt"]
            .iter()
            .map(|w| (*w).to_owned())
            .collect();
        let targets = collect("sed", &words, root.path(), false).unwrap();
        let entries: Vec<_> = targets
            .items
            .iter()
            .map(|t| (t.action, t.follow, t.path.clone()))
            .collect();
        assert_eq!(
            entries,
            [
                ("read", true, root.path().join("a.txt")),
                ("write", false, root.path().join("a.txt")),
                ("write", false, root.path().join("a.txt.bak")),
            ]
        );
        // A script's own write opens the name and follows a link there.
        let words: Vec<String> = ["-n", "w a.txt", "notes.txt"]
            .iter()
            .map(|w| (*w).to_owned())
            .collect();
        let targets = collect("sed", &words, root.path(), false).unwrap();
        assert!(
            targets
                .items
                .iter()
                .any(|t| t.action == "write" && t.follow && t.path == root.path().join("a.txt"))
        );
    }

    #[test]
    fn line_and_column_readers_read_their_operands_with_listed_options() {
        let arguments = |words: &[&str]| words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
        for (leaf, words, read) in [
            ("nl", vec!["-ba", "-w", "4", "a.txt"], vec!["a.txt"]),
            (
                "comm",
                vec!["-12", "a.txt", "b.txt"],
                vec!["a.txt", "b.txt"],
            ),
            ("comm", vec!["-3", "-", "b.txt"], vec!["b.txt"]),
            (
                "paste",
                vec!["-sd,", "a.txt", "b.txt"],
                vec!["a.txt", "b.txt"],
            ),
            ("column", vec!["-t", "-s", ",", "a.csv"], vec!["a.csv"]),
            ("nl", vec!["-ba"], vec![]),
        ] {
            let found =
                files(leaf, &arguments(&words)).unwrap_or_else(|| panic!("{leaf} {words:?}"));
            assert!(found.iter().all(|(write, _)| !write), "{leaf} {words:?}");
            let paths: Vec<_> = found.iter().map(|(_, p)| p.as_str()).collect();
            assert_eq!(paths, read, "{leaf} {words:?}");
            assert!(read_only(leaf, &arguments(&words)), "{leaf} {words:?}");
        }
        for (leaf, words) in [
            ("nl", vec!["a.txt", "b.txt"]),
            ("comm", vec!["a.txt", "b.txt", "c.txt"]),
            ("column", vec!["--output-width", "80", "a.txt"]),
            ("less", vec!["-o", "log.txt", "a.txt"]),
            ("less", vec!["a.txt", "-N"]),
            ("more", vec!["-n", "5", "a.txt"]),
        ] {
            assert!(!read_only(leaf, &arguments(&words)), "{leaf} {words:?}");
        }
    }

    #[test]
    fn pagers_never_establish_read_only_or_complete_file_effects() {
        for executable in [
            "less",
            "more",
            "/bin/less",
            "/usr/bin/less",
            "/bin/more",
            "/usr/bin/more",
        ] {
            for words in [
                vec!["a.txt"],
                vec!["-N", "a.txt"],
                vec!["--", "a.txt"],
                vec!["+!helper", "a.txt"],
            ] {
                let arguments: Vec<String> = words.iter().map(|word| (*word).into()).collect();
                assert!(!read_only(executable, &arguments));
                assert!(files(executable, &arguments).is_none());
                assert!(collect(executable, &arguments, Path::new("/"), false).is_none());
            }
        }
    }

    #[test]
    fn fixed_awk_and_jq_programs_admit_reads_and_reject_helpers_and_environment_access() {
        for script in ["{print $1}", "{ print $1, $2 }", "{print $0}"] {
            assert!(awk(script));
        }
        for script in [
            "{print ENVIRON}",
            "{print $1 > \"out\"}",
            "{system(\"id\")}",
            "{print $1; getline}",
        ] {
            assert!(!awk(script));
        }
        for script in [
            ".",
            ".name",
            ".items[].name",
            ".items[0]",
            ".[\"some-key\"]",
            ".items | length",
            "keys",
        ] {
            assert!(jq(script), "{script}");
        }
        for script in [
            "env",
            "$ENV",
            "input",
            ". | inputs",
            "include \"helper\"; .",
            ".[env.KEY]",
            ".[env:]",
            ".[input:]",
            ".foo..",
            ".foo | debug",
        ] {
            assert!(!jq(script), "{script}");
        }
    }

    #[test]
    fn jq_variable_and_output_options_are_modeled_but_program_loads_are_not() {
        let model = |arguments: &[&str]| {
            let arguments: Vec<String> = arguments.iter().map(|a| (*a).to_owned()).collect();
            read_only("jq", &arguments)
        };
        for arguments in [
            &["-n", "--arg", "sha", "abc123", "{sha: $sha}"][..],
            &["--argjson", "limit", "3", "limit($limit; .[])"],
            &["-r", "--indent", "2", "{head_sha,event}"],
            &["-j", "--tab", ".name"],
            // Options keep their meaning after the program and its inputs.
            &[".name", "-c", "item"],
            &["{sha: $sha}", "item", "--arg", "sha", "abc123", "-r"],
        ] {
            assert!(model(arguments), "{arguments:?}");
        }
        for arguments in [
            &["--arg", "sha"][..],
            &["--indent", "two", "."],
            &["-L", "lib", "."],
            &[".", "item", "-L", "lib"],
            &[".", "item", "-Llib"],
            &[".", "item", "--args", "one"],
            &[".", "item", "--unknown"],
            &["--args", ".", "one"],
            &["-n", "$ENV.HOME"],
        ] {
            assert!(!model(arguments), "{arguments:?}");
        }
    }

    #[test]
    fn jq_data_file_options_name_literal_reads_in_addition_to_input_operands() {
        for flag in ["--slurpfile", "--rawfile"] {
            for (arguments, paths) in [
                (
                    vec!["-n", flag, "data", "binding", "$data"],
                    vec!["binding"],
                ),
                (
                    vec![flag, "data", "-", "$data", "input.json", "-"],
                    vec!["input.json", "-"],
                ),
                (
                    vec![flag, "--arg", "--", ".", "input.json"],
                    vec!["input.json", "--"],
                ),
                (vec![".", "--", flag], vec![flag]),
                (
                    vec![".", "input.json", flag, "data", "binding"],
                    vec!["input.json", "binding"],
                ),
                (
                    vec![flag, "data", "binding", "-f", "program.jq", "input.json"],
                    vec!["input.json", "binding", "program.jq"],
                ),
            ] {
                let arguments: Vec<_> = arguments.into_iter().map(str::to_owned).collect();
                assert!(read_only("jq", &arguments), "{arguments:?}");
                assert_eq!(
                    files("jq", &arguments),
                    Some(paths.into_iter().map(|path| (false, path.into())).collect()),
                    "{arguments:?}"
                );
            }
            for arguments in [
                vec![flag],
                vec![flag, "data"],
                vec![flag, "data", "binding"],
                vec![flag, "data", "", "$data"],
                vec![flag, "data", "binding\0other", "$data"],
                vec![".", flag, "data"],
                vec![flag, "data", "binding", "include \"helper\"; $data"],
            ] {
                let arguments: Vec<_> = arguments.into_iter().map(str::to_owned).collect();
                assert!(!read_only("jq", &arguments), "{arguments:?}");
                assert_eq!(files("jq", &arguments), None, "{arguments:?}");
            }
        }
    }

    #[test]
    fn jq_program_files_are_reads_only_right_after_their_option() {
        let words = |arguments: &[&str]| {
            arguments
                .iter()
                .map(|word| (*word).to_owned())
                .collect::<Vec<_>>()
        };
        for arguments in [
            &["-f", "program.jq", "input.json"][..],
            &["--from-file", "program.jq", "input.json"],
            &["-rf", "program.jq", "input.json", "-c"],
            &["-c", "-fr", "program.jq", "input.json"],
        ] {
            assert_eq!(
                files("jq", &words(arguments)),
                Some(vec![
                    (false, "input.json".into()),
                    (false, "program.jq".into())
                ]),
                "{arguments:?}"
            );
        }
        // jq takes its first positional argument as the program file, so these
        // name another program than the word after the option.
        for arguments in [
            &["input.json", "-f", "program.jq"][..],
            &["-f"],
            &["-f", "-r", "program.jq"],
            &["-f", "one.jq", "-f", "two.jq"],
            &["-Lf", "program.jq"],
        ] {
            assert_eq!(files("jq", &words(arguments)), None, "{arguments:?}");
        }
    }
}
