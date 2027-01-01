//! Portable Unix mkdir footprint. Missing parents stay below each destination's
//! resolved operand. Modes and unknown options stay partial.
use std::path::{Component, Path};

pub struct Footprint<'a> {
    pub destinations: Vec<&'a str>,
    pub complete: bool,
}

#[must_use]
pub fn parse<'a>(executable: &str, arguments: &[&'a str]) -> Option<Footprint<'a>> {
    if !matches!(executable, "mkdir" | "/bin/mkdir" | "/usr/bin/mkdir") {
        return None;
    }
    let mut result = Footprint {
        destinations: Vec::new(),
        complete: cfg!(any(unix, windows)),
    };
    let mut options = true;
    let mut terminated = false;
    for &word in arguments {
        if options && word == "--" {
            options = false;
            terminated = true;
        } else if options && word.starts_with('-') && word != "-" {
            result.complete &=
                !word.starts_with("--") && word[1..].bytes().all(|flag| flag == b'p');
        } else {
            options = false;
            result.complete &= (terminated || !word.starts_with('-') || word == "-")
                && !Path::new(word)
                    .components()
                    .any(|part| part == Component::ParentDir);
            result.destinations.push(word);
        }
    }
    result.complete &= !result.destinations.is_empty();
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_directory_creation_is_complete() {
        let found = parse("/bin/mkdir", &["-p", "--", "-one", "two/three"]).unwrap();
        assert_eq!(found.destinations, ["-one", "two/three"]);
        assert_eq!(found.complete, cfg!(any(unix, windows)));
        for words in [
            &[][..],
            &["-p"],
            &["-m", "777", "out"],
            &["--mode=777", "out"],
            &["out", "-p"],
            &["-p", "out/../other"],
        ] {
            assert!(!parse("mkdir", words).unwrap().complete, "{words:?}");
        }
        assert!(parse("./mkdir", &["out"]).is_none());
    }
}
