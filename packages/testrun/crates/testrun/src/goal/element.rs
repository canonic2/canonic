//! Read goal words as the shared browser or device element type.
use super::syntax::Word;
use crate::browser::page::valid_regex;
pub(crate) use canonic_driver_kit::element::{Element, Kind};
use canonic_driver_kit::element::{Name, Part};

pub(super) fn parse(words: &[Word], bare: Kind) -> Result<Element, String> {
    let (words, nth) = match words {
        [rest @ .., keyword, number] if keyword.is("nth") && !rest.is_empty() => {
            let number = number.text.parse().ok().filter(|n| *n > 0);
            (rest, Some(number.ok_or("`nth` takes a positive number")?))
        }
        _ => (words, None),
    };
    let mut segments: Vec<&[Word]> = words.split(|word| word.is("in")).collect();
    let frame = match segments.last() {
        Some([keyword, name]) if segments.len() > 1 && keyword.is("frame") => {
            let name = name.text.clone();
            segments.pop();
            Some(name)
        }
        _ => None,
    };
    let mut parts = segments
        .iter()
        .map(|segment| part(segment, &bare))
        .collect::<Result<Vec<_>, _>>()?;
    let containers = parts.split_off(1);

    Element::new(parts.remove(0), containers, frame, nth)
}

fn keyword(word: &Word) -> Option<Kind> {
    word.literal().then(|| Kind::keyword(&word.text)).flatten()
}

fn read_name(word: &Word) -> Result<Name, String> {
    match word.pattern() {
        Some(source) => {
            check_pattern(source)?;
            Name::pattern(source)
        }
        None => Name::literal(&word.text),
    }
}

fn part(words: &[Word], bare: &Kind) -> Result<Part, String> {
    match words {
            [word] => match keyword(word) {
                Some(kind @ Kind::Role(_)) => Ok(Part { kind, name: None }),
                Some(_) => Err(format!(
                    "`{0}` needs a name after it; write `'{0}'` to find that word",
                    word.text
                )),
                None => Ok(Part {
                    kind: bare.clone(),
                    name: Some(read_name(word)?),
                }),
            },
            [kind, name] => Ok(Part {
                kind: keyword(kind).ok_or_else(|| {
                    format!(
                        "`{}` is not a kind of element; use a role such as button, link, heading or textbox, or text, field or testid, and quote a name that contains spaces",
                        kind.text
                    )
                })?,
                name: Some(if kind.is("testid") {
                    Name::literal(&name.text)?
                } else {
                    read_name(name)?
                }),
            }),
            [] => Err("name an element, such as `button 'Save'`".to_owned()),
            _ => Err(
                "an element is a kind and a name, such as `button 'Save changes'`; quote a name that contains spaces"
                    .to_owned(),
            ),
        }
}

/// Refuses a pattern the browser's regular expressions would not accept.
pub(super) fn check_pattern(source: &str) -> Result<(), String> {
    valid_regex(source)
        .then_some(())
        .ok_or_else(|| format!("`/{source}/` is not a JavaScript regular expression"))
}

#[cfg(test)]
mod tests {
    use super::super::syntax::words;
    use super::*;
    use crate::browser::page::Locator;

    fn parse(text: &str) -> Result<Element, String> {
        super::parse(&words(text), Kind::Own)
    }

    fn selector(text: &str) -> String {
        parse(text).unwrap().locator().selector().unwrap()
    }

    #[test]
    fn compiles_kinds_names_containers_and_positions() {
        for (text, want) in [
            (
                "button 'Save changes'",
                r#"internal:role=button[name="Save changes"s] >> visible=true"#,
            ),
            ("Save", r#"internal:text="Save"s >> visible=true"#),
            (
                "text 'Settings saved'",
                r#"internal:text="Settings saved"i >> visible=true"#,
            ),
            (
                "tab '/^Members/'",
                "internal:role=tab[name=/^Members/] >> visible=true",
            ),
            (
                "field Password",
                r#"internal:label="Password"s >> visible=true"#,
            ),
            ("dialog", "internal:role=dialog >> visible=true"),
            (
                "button Actions in row 'Sam Rivera' in table Members nth 2",
                r#"internal:role=table[name="Members"s] >> internal:role=row >> internal:has-text="Sam Rivera"i >> internal:role=button[name="Actions"s] >> visible=true >> nth=1"#,
            ),
        ] {
            assert_eq!(selector(text), want, "{text}");
            let element = parse(text).unwrap();
            assert_eq!(parse(&element.to_string()).unwrap(), element, "{text}");
        }
        let framed = parse("text Hi in group Card in frame 'Sign in'").unwrap();
        assert_eq!(framed.frame.as_deref(), Some("Sign in"));
        assert_eq!(
            framed.to_string(),
            "text 'Hi' in group 'Card' in frame 'Sign in'"
        );
    }

    /// Quotes turn keywords back into names.
    #[test]
    fn quoted_words_are_names() {
        assert_eq!(
            selector("'button'"),
            r#"internal:text="button"s >> visible=true"#
        );
        assert_eq!(
            selector("link 'in'"),
            r#"internal:role=link[name="in"s] >> visible=true"#
        );
        assert_eq!(selector("'nth'"), r#"internal:text="nth"s >> visible=true"#);
    }

    #[test]
    fn refuses_elements_it_cannot_read() {
        for (text, needle) in [
            ("", "name an element"),
            ("buton Save", "not a kind"),
            ("button Save changes", "quote a name"),
            ("text", "needs a name"),
            ("button ''", "cannot be empty"),
            ("button Save nth 0", "positive"),
            ("button Save in", "name an element"),
            ("button Save in Billing", "what holds"),
            ("button Save in frame A in row B", "not a kind"),
            ("button '/(/'", "regular expression"),
            (
                "text a in row b in row c in row d in row e in row f",
                "at most",
            ),
        ] {
            let error = parse(text).unwrap_err();
            assert!(error.contains(needle), "{text}: {error}");
        }
    }

    #[test]
    fn a_terminal_clicks_plain_text_only() {
        let plain = |text: &str| {
            let element = parse(text).unwrap();
            element.plain().map(|(text, nth)| (text.to_owned(), nth))
        };
        assert_eq!(plain("Save"), Some(("Save".into(), 1)));
        assert_eq!(plain("'/a/' nth 2"), Some(("/a/".into(), 2)));
        assert_eq!(plain("button"), Some(("button".into(), 1)));
        assert_eq!(plain("button Save"), None);
        assert_eq!(plain("Save in dialog"), None);
    }

    #[test]
    fn frame_names_cannot_leave_their_selector() {
        let Locator::Css { selector } = Element::frame_locator("a\"] >> b\\") else {
            panic!("a frame is found by its attributes");
        };
        assert!(
            selector.starts_with(r#"iframe[title="a\22 ] \3e \3e  b\5c "],"#),
            "{selector}"
        );
        assert!(Element::frame_locator("a >> b").selector().is_ok());
    }
}
