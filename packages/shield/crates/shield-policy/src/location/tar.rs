//! Recognition of tar invocations that only list an archive's members.

/// Options that change how a listing is read or printed. None of them writes
/// a file or starts a program other than a decompressor.
const FLAGS: &str = "tvzjJ";
const LONG_FLAGS: [&str; 7] = [
    "--list",
    "--verbose",
    "--gzip",
    "--bzip2",
    "--xz",
    "--zstd",
    "--numeric-owner",
];

/// Whether tar only lists a local archive or its standard input. Any option
/// outside the fixed set may write files or start a program.
pub(super) fn lists_members(arguments: &[String]) -> bool {
    let mut rest = arguments.iter().map(String::as_str);
    let mut listing = false;
    let mut first = true;
    while let Some(argument) = rest.next() {
        // The first word may omit its dash, as in `tar tzf acme.tar.gz`. Its
        // values are then always separate words.
        let bundled = std::mem::take(&mut first) && !argument.starts_with('-');
        if argument == "--" {
            break;
        }
        if argument.starts_with("--") {
            let known = if argument == "--file" {
                rest.next().is_some_and(local)
            } else if let Some(archive) = argument.strip_prefix("--file=") {
                local(archive)
            } else {
                listing |= argument == "--list";
                LONG_FLAGS.contains(&argument)
            };
            if !known {
                return false;
            }
            continue;
        }
        let Some(cluster) = argument
            .strip_prefix('-')
            .or_else(|| bundled.then_some(argument))
        else {
            continue; // A member name.
        };
        for (at, option) in cluster.char_indices() {
            if option == 'f' {
                let attached = &cluster[at + 1..];
                let archive = if bundled || attached.is_empty() {
                    rest.next()
                } else {
                    Some(attached)
                };
                if !archive.is_some_and(local) {
                    return false;
                }
                if !bundled {
                    break;
                }
            } else if FLAGS.contains(option) {
                listing |= option == 't';
            } else {
                return false;
            }
        }
    }
    listing
}

/// GNU tar opens an archive name with a colon through a remote shell.
fn local(archive: &str) -> bool {
    !archive.is_empty() && !archive.contains(':')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lists(source: &str) -> bool {
        let arguments: Vec<_> = source.split_whitespace().map(str::to_owned).collect();
        lists_members(&arguments)
    }

    #[test]
    fn only_known_listing_forms_leave_files_in_place() {
        for source in [
            "-tf acme.tar",
            "-tzf acme.tar.gz",
            "-tvJfacme.tar.xz",
            "-t -z -f acme.tar.gz docs/a.md",
            "tzf acme.tar.gz docs",
            "ft acme.tar",
            "--list --file=acme.tar",
            "--list --verbose --file acme.tar",
            "-tf - -- --extract",
        ] {
            assert!(lists(source), "{source}");
        }
        for source in [
            "",
            "-f acme.tar",
            "-xf acme.tar",
            "xzf acme.tar.gz",
            "-tf",
            "-tf host:acme.tar",
            "--list --file=host:acme.tar",
            "-ft acme.tar",
            "-tf acme.tar -x",
            "-tf acme.tar --to-command=acme",
            "-tf acme.tar --checkpoint-action=exec=acme",
            "-tf acme.tar -I acme",
            "-tf acme.tar --index-file=acme.txt",
            "-tf acme.tar --file",
        ] {
            assert!(!lists(source), "{source}");
        }
    }
}
