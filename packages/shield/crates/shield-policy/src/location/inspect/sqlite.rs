//! Recognizes read-only `sqlite3` queries.
//!
//! `-readonly` protects the database, but not other files: dot-commands, the
//! shell's own SQL functions and `VACUUM INTO` can still write or run programs.
//! Reading a WAL database can add its `-shm` and `-wal` files beside it. Like the
//! index `git status` refreshes, those don't count as a change.

/// SQL functions of the `sqlite3` shell that write a file or run code.
const EFFECTS: &[&str] = &["writefile", "edit", "load_extension"];

/// Whether `sqlite3` opens its database with `-readonly` and runs only queries
/// given as arguments. It accepts options after the database too, so every word
/// counts. Without SQL it reads commands from standard input.
pub(in crate::location) fn queries(arguments: &[String]) -> bool {
    let mut words = arguments.iter().map(String::as_str);
    let mut readonly = false;
    let mut operands = Vec::new();
    while let Some(word) = words.next() {
        let Some(option) = word.strip_prefix('-') else {
            operands.push(word);
            continue;
        };
        match option.strip_prefix('-').unwrap_or(option) {
            "readonly" => readonly = true,
            "ascii" | "bail" | "batch" | "box" | "column" | "csv" | "echo" | "header" | "html"
            | "json" | "line" | "list" | "markdown" | "nofollow" | "noheader" | "quote"
            | "safe" | "stats" | "table" | "tabs" => {}
            "newline" | "nullvalue" | "separator" => {
                words.next();
            }
            _ => return false,
        }
    }
    readonly && operands.len() > 1 && operands[1..].iter().all(|sql| only_reads(sql))
}

/// Splitting at a `;` inside a string only adds a part that starts with no
/// known statement, so it can't hide one.
fn only_reads(sql: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let named =
        |names: &[&str], found: &str| names.iter().any(|name| name.eq_ignore_ascii_case(found));
    !sql.trim().is_empty()
        && !sql.split(|c| !word(c)).any(|found| named(EFFECTS, found))
        && sql
            .split(';')
            .map(str::trim)
            .filter(|statement| !statement.is_empty())
            .all(|statement| {
                let end = statement.find(|c| !word(c)).unwrap_or(statement.len());
                named(
                    &["select", "with", "values", "explain", "pragma"],
                    &statement[..end],
                )
            })
}

#[cfg(test)]
mod tests {
    use super::queries;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_owned()).collect()
    }

    #[test]
    fn sqlite_accepts_read_only_queries() {
        for allowed in [
            &["-readonly", "acme.db", "SELECT 1"][..],
            &[
                "--readonly",
                "-header",
                "-csv",
                "acme.db",
                "select * from orders;",
            ],
            &[
                "-separator",
                "|",
                "acme.db",
                "SELECT 1; SELECT 2",
                "-readonly",
            ],
            &[
                "-readonly",
                "acme.db",
                "PRAGMA table_info(orders)",
                "VALUES (1)",
            ],
            &[
                "-readonly",
                "acme.db",
                "\n  WITH o AS (SELECT 1) SELECT * FROM o",
            ],
            &["-readonly", "acme.db", "SELECT credit, edited FROM orders"],
        ] {
            assert!(queries(&args(allowed)), "{allowed:?}");
        }
    }

    #[test]
    fn sqlite_rejects_writes_commands_and_unseen_sql() {
        for rejected in [
            &["acme.db", "SELECT 1"][..],
            &["-readonly", "acme.db"],
            &["-readonly", "acme.db", ""],
            &["-readonly", "acme.db", ".output out.txt"],
            &["-readonly", "acme.db", " .shell id"],
            &["-readonly", "-cmd", ".once out.txt", "acme.db", "SELECT 1"],
            &["-readonly", "acme.db", "SELECT 1", "-cmd", ".shell id"],
            &["-readonly", "-init", "setup.sql", "acme.db", "SELECT 1"],
            &["-readonly", "acme.db", "VACUUM INTO 'copy.db'"],
            &["-readonly", "acme.db", "SELECT 1; VACUUM INTO 'copy.db'"],
            &["-readonly", "acme.db", "ATTACH 'other.db' AS other"],
            &["-readonly", "acme.db", "DELETE FROM orders"],
            &["-readonly", "acme.db", "SELECT WriteFile('out', 'x')"],
            &["-readonly", "acme.db", "SELECT \"edit\"('x', 'vim')"],
            &["-readonly", "acme.db", "SELECT load_extension('./x')"],
            &["-readonly", "acme.db", "/* x */ VACUUM INTO 'copy.db'"],
        ] {
            assert!(!queries(&args(rejected)), "{rejected:?}");
        }
    }
}
