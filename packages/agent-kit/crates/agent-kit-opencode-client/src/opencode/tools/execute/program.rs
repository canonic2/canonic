use super::{
    BTreeMap, Cancel, Catalog, Duration, Error, Host, Limits, Value, agents, identifier_chars, json,
};

/// An admitted session identity and an untrusted proposed script.
/// No request can change the application's execution limits.
pub struct Program<'a> {
    pub(super) original: &'a str,
    session: &'a str,
    code: String,
    inputs: BTreeMap<&'a str, String>,
    background: bool,
    timeout: Option<Duration>,
    collision: Option<(usize, usize)>,
}

/// A successful result and captured output. Select what to disclose.
pub struct Report {
    pub value: Value,
    pub logs: Vec<String>,
}

pub(super) enum Source<'a> {
    Plain(&'a str),
    Structured(&'a Program<'a>),
}

impl Source<'_> {
    pub(super) fn original(&self) -> &str {
        match self {
            Self::Plain(source) => source,
            Self::Structured(program) => program.original,
        }
    }
    pub(super) fn configure(self, config: &mut Value) {
        match self {
            Self::Plain(source) => config["body"] = source.into(),
            Self::Structured(program) => {
                config["body"] = program.code.as_str().into();
                config["bindings"] = program.bindings();
            }
        }
    }
}

fn name(value: &str) -> bool {
    identifier_chars(value, true)
}

fn opener(line: &str) -> Option<(&str, &str)> {
    let rest = line
        .trim()
        .strip_prefix("//")?
        .trim_start()
        .strip_prefix("@input:")?;
    let (key, right) = rest.split_once("<<")?;
    let key = key.trim();
    let tag = right.trim();
    let tag = if let Some(quote @ ('\'' | '"')) = tag.chars().next() {
        tag.strip_prefix(quote)?.strip_suffix(quote)?
    } else {
        tag
    };
    (name(key) && name(tag)).then_some((key, tag))
}

fn strip_cr(line: &str) -> &str {
    line.strip_suffix('\r').unwrap_or(line)
}

impl<'a> Program<'a> {
    #[must_use]
    pub fn schema() -> Value {
        json!({"type":"object","properties":{"code":{"type":"string"},"timeout":{"type":"integer","minimum":1},"background":{"type":"boolean"}},"required":["code"],"additionalProperties":false})
    }

    /// Split named input blocks before compilation, preserving JavaScript
    /// line numbers. No shell, expansion or file access occurs here.
    ///
    /// # Errors
    /// Refuses invalid sessions, unsupported options, excess source bytes,
    /// duplicate input names and unterminated leading blocks.
    pub fn parse(session: &'a str, arguments: &'a Value, max_bytes: usize) -> Result<Self, Error> {
        crate::opencode::workers::child_id(session).map_err(|_| Error::Input)?;
        let fields = arguments.as_object().ok_or(Error::Input)?;
        if fields
            .keys()
            .any(|s| !matches!(s.as_str(), "code" | "timeout" | "background"))
        {
            return Err(Error::Input);
        }
        let original = arguments["code"].as_str().ok_or(Error::Input)?;
        if original.len() > max_bytes {
            return Err(Error::Limit);
        }
        let timeout = arguments
            .get("timeout")
            .map(|n| {
                n.as_u64()
                    .filter(|n| *n > 0 && *n <= 9_007_199_254_740_991)
                    .map(Duration::from_millis)
                    .ok_or(Error::Input)
            })
            .transpose()?;
        let background = arguments
            .get("background")
            .map(|b| b.as_bool().ok_or(Error::Input))
            .transpose()?
            .unwrap_or(false);
        let mut program = Self {
            original,
            session,
            code: String::new(),
            inputs: BTreeMap::new(),
            timeout,
            background,
            collision: None,
        };
        program.extract()?;
        Ok(program)
    }

    fn extract(&mut self) -> Result<(), Error> {
        let mut lines = self.original.split('\n').collect::<Vec<_>>();
        let mut tags = BTreeMap::new();
        // Index possible terminators so unmatched comments in a long
        // script don't repeatedly search the rest of the source.
        let mut ends = BTreeMap::<&str, Vec<usize>>::new();
        for (i, &line) in lines.iter().enumerate() {
            let tag = strip_cr(line);
            if name(tag) {
                ends.entry(tag).or_default().push(i);
            }
        }
        let mut started = false;
        let mut i = 0;
        while i < lines.len() {
            let line = strip_cr(lines[i]);
            if let Some((key, tag)) = opener(line) {
                let close = ends
                    .get(tag)
                    .and_then(|positions| positions.get(positions.partition_point(|&j| j <= i)));
                if let Some(&end) = close {
                    if self.inputs.contains_key(key) {
                        return Err(Error::Input);
                    }
                    let text = lines[i + 1..end].join("\n");
                    self.inputs.insert(key, strip_cr(&text).to_owned());
                    tags.insert(tag, i + 1);
                    lines[i..=end].fill("");
                    i = end + 1;
                    continue;
                }
                if !started {
                    return Err(Error::Input);
                }
            }
            if self.collision.is_none()
                && let Some(&start) = tags.get(line)
            {
                self.collision = Some((start, i + 1));
            }
            started |= !line.trim().is_empty();
            i += 1;
        }
        self.code = lines.join("\n");
        Ok(())
    }

    /// The request's preferred foreground wait, including the caller's
    /// fallback. A zero wait requests immediate background handling. The
    /// host owns scheduling, persistence and cancellation.
    #[must_use]
    pub fn foreground(&self, fallback: Duration) -> Duration {
        if self.background {
            Duration::ZERO
        } else {
            self.timeout.unwrap_or(fallback)
        }
    }

    /// The selected release's optional scheduling policy. This is a
    /// foreground wait only and never replaces host runtime limits.
    #[must_use]
    pub fn opencode_foreground(&self, release: crate::opencode::config::Release) -> Duration {
        use crate::opencode::config::Release;
        let wait = self.foreground(Duration::from_secs(120));
        match release {
            Release::V2_6_7 => wait,
            Release::V2_7_0 | Release::Development => wait.min(Duration::from_secs(600)),
        }
    }

    #[must_use]
    pub fn code(&self) -> &str {
        &self.code
    }

    /// Apply the selected release's foreground wait to this admitted script.
    ///
    /// # Errors
    /// Refuses missing identities or an unrepresentable timer.
    pub fn job(
        &self,
        id: &str,
        call: &str,
        now: super::Instant,
        release: crate::opencode::config::Release,
    ) -> Result<super::job::Job, Error> {
        super::job::Job::new(
            self.session,
            id,
            call,
            now,
            self.opencode_foreground(release),
        )
    }

    /// Check after a parse failure for a possible early terminator.
    /// Returns the one-based opener and repeated terminator lines.
    #[must_use]
    pub fn collision(&self) -> Option<(usize, usize)> {
        self.collision
    }

    /// Exact bindings for a selected runtime. No implicit input object
    /// for scripts with no blocks.
    #[must_use]
    pub fn bindings(&self) -> Value {
        let mut bindings = json!({"sessionID":self.session});
        if !self.inputs.is_empty() {
            bindings["inputs"] = json!(self.inputs);
        }
        bindings
    }

    /// Execute a fresh program with tools under `tools`, input bindings
    /// and captured console output. Supply an agent backend only after
    /// reviewing the desired capabilities. Use an explicit return.
    ///
    /// # Errors
    /// As in [`Catalog::run`], including denial of the original source.
    pub fn run(
        &self,
        catalog: &Catalog,
        limits: &Limits,
        cancel: &Cancel,
        host: &mut impl Host,
        backend: Option<&mut dyn agents::Backend>,
    ) -> Result<Report, Error> {
        let Some(backend) = backend else {
            return catalog.invoke(Source::Structured(self), limits, cancel, host, None);
        };
        let result = catalog.invoke(
            Source::Structured(self),
            limits,
            cancel,
            host,
            Some(agents::Session::new(backend)),
        );
        backend.finish()?;
        result
    }
}
