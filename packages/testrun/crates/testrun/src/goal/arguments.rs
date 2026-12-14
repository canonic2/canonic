//! Goal arguments: the values behind `${{ name }}` and `${{ secrets.name }}`.
//!
//! A goal declares its arguments and secrets in front matter. Argument values
//! come from the suite request, then `testrun.yml`, then the declared default.
//! Secrets have no default and are read only from the environment, so they
//! never appear in a goal, in configuration or on a command line.

use std::collections::BTreeMap;

/// The prefix of the environment variable that holds a secret.
const SECRET_PREFIX: &str = "TESTRUN_SECRET_";
/// What reports and snapshots show in place of a secret.
const MASKED: &str = "[SECRET]";

/// The values a suite offers its goals.
#[derive(Clone, Default)]
pub(crate) struct Inputs {
    arguments: BTreeMap<String, String>,
    /// Secret values by environment variable name.
    secrets: BTreeMap<String, String>,
}

impl Inputs {
    /// `arguments`, and the secrets in this process's environment.
    pub(crate) fn from_environment(arguments: BTreeMap<String, String>) -> Self {
        let secrets = std::env::vars_os()
            .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
            .filter(|(name, _)| name.starts_with(SECRET_PREFIX))
            .collect();
        Self { arguments, secrets }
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
        Mask::new(self.secrets.values())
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
            // Evidence also writes values as JSON and as quoted goal words.
            for quoted in [
                serde_json::json!(secret).to_string(),
                super::syntax::quote_word(secret),
            ] {
                let inner = quoted
                    .strip_prefix(['"', '\''])
                    .and_then(|q| q.strip_suffix(['"', '\'']));
                spellings.extend(inner.map(str::to_owned));
            }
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

#[cfg(test)]
mod tests {
    use super::*;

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
