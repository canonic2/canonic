//! Goal arguments: the values behind `${{ name }}` and `${{ secrets.name }}`.
//!
//! A goal declares its arguments and secrets in front matter. Argument values
//! come from the suite request, then `testrun.yml`, then the declared default.
//! Secrets have no default and are read only from the environment, so they
//! never appear in a goal, in configuration or on a command line.

use std::collections::BTreeMap;

/// The prefix of the environment variable that holds a secret.
const SECRET_PREFIX: &str = "TESTRUN_SECRET_";
const CONNECTION_PREFIX: &str = "TESTRUN_CONNECTION_";
/// Holds the test agent for workflows that ask one.
const AGENT: &str = "TESTRUN_AGENT";
/// What reports and snapshots show in place of a secret.
const MASKED: &str = "[SECRET]";

/// The values a suite offers its goals.
#[derive(Clone, Default)]
pub(crate) struct Inputs {
    pub(super) arguments: BTreeMap<String, String>,
    /// Secret, test connection and test agent values by environment variable name.
    secrets: BTreeMap<String, String>,
}

impl Inputs {
    /// `arguments`, and the secrets in this process's environment.
    pub(crate) fn from_environment(arguments: BTreeMap<String, String>) -> Self {
        let secrets = std::env::vars_os()
            .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
            .filter(|(name, _)| {
                name.starts_with(SECRET_PREFIX)
                    || name.starts_with(CONNECTION_PREFIX)
                    || name == AGENT
            })
            .collect();
        Self { arguments, secrets }
    }

    pub(super) fn binding(&self, name: &str) -> Option<&str> {
        self.secrets
            .get(&format!("{CONNECTION_PREFIX}{name}"))
            .map(String::as_str)
    }

    pub(super) fn agent(&self) -> Option<&str> {
        self.secrets.get(AGENT).map(String::as_str)
    }

    #[cfg(test)]
    pub(crate) fn fixed(arguments: &[(&str, &str)], secrets: &[(&str, &str)]) -> Self {
        let owned = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect()
        };
        Self {
            arguments: owned(arguments),
            secrets: owned(secrets),
        }
    }
}

/// The environment variable that holds secret `name`.
fn secret_variable(name: &str) -> String {
    format!(
        "{SECRET_PREFIX}{}",
        name.to_ascii_uppercase().replace('-', "_")
    )
}

/// Whether `name` can name an argument or a secret.
pub(crate) fn valid_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

/// One goal's resolved arguments and secrets.
#[derive(Default)]
pub(crate) struct Values {
    arguments: BTreeMap<String, String>,
    secrets: BTreeMap<String, String>,
}

impl Values {
    /// Resolves what a goal declares. Every declared value must exist, used
    /// or not, so a goal never stops halfway for a missing one.
    pub(crate) fn resolve(
        declared: BTreeMap<String, Option<String>>,
        secrets: Vec<String>,
        inputs: &Inputs,
    ) -> Result<Self, String> {
        if let Some(name) = declared
            .keys()
            .chain(&secrets)
            .find(|name| !valid_name(name))
        {
            return Err(format!(
                "`{name}` must start with a letter or `_` and use only letters, digits, `-` and `_`"
            ));
        }
        let mut values = Self::default();
        for (name, default) in declared {
            let value = inputs
                .arguments
                .get(&name)
                .cloned()
                .or(default)
                .ok_or_else(|| {
                    format!("argument `{name}` has no value; pass `--arg {name}=VALUE`, set it under `goals.args` in testrun.yml or give it a default")
                })?;
            values.arguments.insert(name, value);
        }
        for name in secrets {
            let variable = secret_variable(&name);
            let value = inputs
                .secrets
                .get(&variable)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    format!(
                        "secret `{name}` has no value; set the environment variable `{variable}`"
                    )
                })?;
            values.secrets.insert(name, value.clone());
        }
        Ok(values)
    }

    /// The value `${{ reference }}` stands for.
    pub(crate) fn get(&self, reference: &str) -> Result<String, String> {
        let (group, name, field) = match reference.strip_prefix("secrets.") {
            Some(name) => (&self.secrets, name, "secrets"),
            None => (&self.arguments, reference, "args"),
        };
        if !valid_name(name) {
            return Err(format!(
                "`${{{{ {reference} }}}}` must hold one name, such as `url` or `secrets.token`"
            ));
        }
        group.get(name).cloned().ok_or_else(|| {
            format!("`{name}` is not declared; add it to `{field}` in the front matter")
        })
    }

    /// Whether `text` holds a secret.
    pub(crate) fn exposes_secret(&self, text: &str) -> bool {
        self.secrets.values().any(|value| text.contains(value))
    }

    pub(crate) fn mask(&self) -> Mask {
        self.mask_with(&[])
    }

    pub(super) fn mask_with(&self, extra: &[String]) -> Mask {
        Mask::new(self.secrets.values().chain(extra))
    }
}

/// Replaces secrets in text that leaves the run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Mask(Vec<String>);

impl Mask {
    fn new<'a>(secrets: impl Iterator<Item = &'a String>) -> Self {
        let mut spellings = Vec::new();
        for secret in secrets {
            spellings.push(secret.clone());
            // A program can trim the value, or print its lines apart, as a
            // terminal does. Short lines, such as `{`, are ordinary text.
            let lines = secret.lines().map(str::trim);
            spellings.extend(lines.filter(|l| l.len() >= 8).map(str::to_owned));
            spellings.extend(Some(secret.trim().to_owned()).filter(|s| !s.is_empty()));
            // A page's address holds the value as a form, a script or the
            // URL's path, query or fragment encodes it.
            spellings.push(url::form_urlencoded::byte_serialize(secret.as_bytes()).collect());
            spellings.push(percent_encoded(secret, |c| {
                !c.is_ascii_alphanumeric() && !b"-_.!~*'()".contains(&c)
            }));
            for reserved in [&b" \"#<>?^`{}"[..], b" \"#<>'", b" \"<>`"] {
                spellings.push(percent_encoded(secret, |c| reserved.contains(&c)));
            }
            // Evidence also writes values as JSON, as JSON that a text inside
            // JSON holds, and as quoted goal words.
            let inner = |quoted: String| {
                let quoted = quoted.strip_prefix(['"', '\''])?;
                quoted.strip_suffix(['"', '\'']).map(str::to_owned)
            };
            let json = |text: &str| inner(serde_json::json!(text).to_string());
            let once = json(secret);
            spellings.extend(once.as_deref().and_then(json));
            spellings.extend(once);
            spellings.extend(inner(super::syntax::quote_word(secret)));
        }
        // Longest first, so a secret that contains another is hidden whole.
        spellings.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        spellings.dedup();
        Self(spellings)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn apply(&self, text: &str) -> String {
        self.0.iter().fold(text.to_owned(), |text, secret| {
            text.replace(secret.as_str(), MASKED)
        })
    }

    /// Masks text that was cut at its end, which can hold the start of a
    /// secret.
    pub(crate) fn apply_cut(&self, text: &str) -> String {
        let mut masked = self.apply(text);
        let part = self
            .0
            .iter()
            .flat_map(|secret| secret.char_indices().skip(1).map(|(end, _)| &secret[..end]))
            .filter(|start| masked.ends_with(start))
            .map(str::len)
            .max();
        masked.truncate(masked.len() - part.unwrap_or(0));
        masked
    }

    /// Masks `text` in place.
    pub(crate) fn hide(&self, text: &mut String) {
        if !self.is_empty() {
            *text = self.apply(text);
        }
    }

    /// Masks every string in `value`.
    pub(crate) fn hide_value(&self, value: &mut serde_json::Value) {
        match value {
            serde_json::Value::String(text) => self.hide(text),
            serde_json::Value::Array(items) => items.iter_mut().for_each(|v| self.hide_value(v)),
            serde_json::Value::Object(fields) => {
                fields.values_mut().for_each(|v| self.hide_value(v));
            }
            _ => {}
        }
    }
}

/// `text` with the bytes `encode` picks, and those no URL holds, as `%XX`.
fn percent_encoded(text: &str, encode: impl Fn(u8) -> bool) -> String {
    let mut out = String::new();
    for c in text.bytes() {
        if c.is_ascii_graphic() && !encode(c) {
            out.push(char::from(c));
        } else {
            out.push_str(&format!("%{c:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_secrets_in_addresses_and_cut_text() {
        let secret = "p?ss wörd&'#1".to_owned();
        let mask = Mask::new([&secret].into_iter());
        let mut url = url::Url::parse("http://acme.test/").unwrap();
        url.set_path(&secret);
        url.set_query(Some(&secret));
        url.set_fragment(Some(&secret));
        url.query_pairs_mut().append_pair("token", &secret);
        assert_eq!(
            mask.apply(url.as_str()),
            "http://acme.test/[SECRET]?[SECRET]&token=[SECRET]#[SECRET]"
        );
        assert_eq!(mask.apply("p%3Fss%20w%C3%B6rd%26'%231"), "[SECRET]");
        assert_eq!(mask.apply_cut("- text: p?ss w"), "- text: ");
        assert_eq!(mask.apply_cut("- text: done"), "- text: done");
    }

    fn declared(pairs: &[(&str, Option<&str>)]) -> BTreeMap<String, Option<String>> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.map(str::to_owned)))
            .collect()
    }

    #[test]
    fn given_values_win_over_defaults_and_missing_ones_are_refused() {
        let inputs = Inputs::fixed(
            &[("url", "http://given")],
            &[("TESTRUN_SECRET_API_KEY", "k")],
        );
        let values = Values::resolve(
            declared(&[("url", Some("http://default")), ("port", Some("80"))]),
            vec!["api-key".into()],
            &inputs,
        )
        .unwrap();
        assert_eq!(values.get("url").unwrap(), "http://given");
        assert_eq!(values.get("port").unwrap(), "80");
        assert_eq!(values.get("secrets.api-key").unwrap(), "k");
        // A secret is not readable as an argument.
        assert!(values.get("api-key").unwrap_err().contains("not declared"));
        assert!(values.get("url || x").unwrap_err().contains("one name"));

        let missing = Values::resolve(declared(&[("team", None)]), Vec::new(), &inputs);
        assert!(missing.err().unwrap().contains("--arg team=VALUE"));
        let missing = Values::resolve(declared(&[]), vec!["token".into()], &inputs);
        assert!(missing.err().unwrap().contains("TESTRUN_SECRET_TOKEN"));
    }

    #[test]
    fn masks_every_spelling_evidence_uses() {
        let secret = "it's \"a\" \\ key".to_owned();
        let mask = Mask::new([&secret, &"key".to_owned()].into_iter());
        for text in [
            secret.clone(),
            serde_json::json!({"password":secret}).to_string(),
            serde_json::json!({"text":serde_json::json!({"password":secret}).to_string()})
                .to_string(),
            crate::goal::syntax::quote_word(&secret),
        ] {
            let masked = mask.apply(&text);
            assert!(masked.contains(MASKED), "{masked}");
            assert!(!masked.contains("\"a"), "{masked}");
            assert!(!masked.contains("key"), "{masked}");
        }
        assert_eq!(Mask::default().apply("key"), "key");
    }

    #[test]
    fn masks_trimmed_secrets_and_lines_printed_apart() {
        let mask = Mask::new([&"hunter2\n".to_owned()].into_iter());
        assert_eq!(mask.apply("token=hunter2 ok"), "token=[SECRET] ok");
        let mask = Mask::new([&"{\nfirst-line\nsecond-line\n}".to_owned()].into_iter());
        assert_eq!(
            mask.apply("{\r\nfirst-line\r\n  second-line"),
            "{\r\n[SECRET]\r\n  [SECRET]"
        );
    }
}
