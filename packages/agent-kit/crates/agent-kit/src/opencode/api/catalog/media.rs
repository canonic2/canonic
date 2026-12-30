//! Bind a model tool call to a connected image or video model, a location
//! and reviewed paths. This layer never selects credentials or opens files.
use super::{Catalog, Error, Location, Request, Response, Selection, Value, json};
use crate::opencode::{
    approval::{Check, Target},
    definitions::Resource,
    models::Binding,
    policy::Policies,
    tools::media::{Input, Kind, Role},
};
use std::path::{Path, PathBuf};

mod jobs;
pub use jobs::{Artifact, Host, Limits, Stage};

/// A fallback order selected by the embedding application. No provider
/// outside this set is eligible, even for a model explicitly requested
/// by the agent. Use one selection per provider, model and variant.
pub struct Options<'a> {
    pub session: &'a str,
    pub models: &'a [Selection<'a>],
    pub settings: &'a Value,
    pub worktree: Option<&'a Path>,
    pub default_path: &'a Path,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Reference,
    Output,
}

struct Source {
    role: Role,
    path: PathBuf,
    target: Target,
}

pub struct Plan<'a> {
    location: Location<'a>,
    input: Input,
    model: String,
    sources: Vec<Source>,
    output: PathBuf,
    target: Target,
    record: Value,
}

fn label(choice: &Selection<'_>) -> Result<String, Error> {
    if choice.provider.contains(['/', '#'])
        || choice.model.contains('#')
        || choice.variant.is_some_and(|v| v.contains('#'))
    {
        return Err(Error::Parameters);
    }
    let mut name = format!("{}/{}", choice.provider, choice.model);
    if let Some(v) = choice.variant {
        name.push('#');
        name.push_str(v);
    }
    Ok(name)
}

fn handles(model: &Value, input: &Input) -> bool {
    let types = &model["capabilities"]["input"];
    types.as_array().is_some_and(|types| {
        types.iter().any(|t| t == "text")
            && (input.references().next().is_none() || types.iter().any(|t| t == "image"))
    })
}

fn parameters(input: &Input, choice: &Selection<'_>, duration: Option<u64>) -> Value {
    let mut body = json!({"prompt":input.value()["prompt"],"model":{"providerID":choice.provider,"id":choice.model}});
    if let Some(value) = choice.variant {
        body["model"]["variant"] = value.into();
    }
    if input.kind() == Kind::Video {
        if let Some(value) = duration {
            body["duration"] = value.into();
        }
        for key in ["duration", "aspect", "resolution", "sound"] {
            if let Some(value) = input.value().get(key) {
                body[key].clone_from(value);
            }
        }
    }
    body
}

fn account(binding: Binding<'_>) -> Value {
    match binding {
        Binding::Anonymous => Value::Null,
        Binding::Credential(id) => json!({"type":"credential","id":id}),
        Binding::Environment(name) => json!({"type":"env","name":name}),
    }
}

impl Catalog<'_> {
    fn recipient(
        &self,
        options: &Options<'_>,
        input: &Input,
        policies: &Policies,
    ) -> Result<(String, Value, Value), Error> {
        let key = match input.kind() {
            Kind::Image => "image_generate",
            Kind::Video => "video_generate",
        };
        let config = &options.settings["experimental"][key];
        let preferred = config["model"].as_str();
        let mut candidates = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for choice in options.models {
            let name = label(choice)?;
            if !seen.insert(name.clone()) {
                return Err(Error::Parameters);
            }
            if input.model().is_some_and(|requested| requested != name) {
                continue;
            }
            let Ok(resolved) = self.select(choice, input.kind().modality(), policies) else {
                continue;
            };
            if !handles(resolved.model, input) {
                continue;
            }
            let selected = preferred == Some(name.as_str());
            let duration = if selected
                && input.kind() == Kind::Video
                && input.value().get("duration").is_none()
            {
                config
                    .get("duration")
                    .map(|v| v.as_u64().filter(|s| *s != 0).ok_or(Error::Parameters))
                    .transpose()?
            } else {
                None
            };
            let body = parameters(input, choice, duration);
            candidates.push((!selected, name, body, account(choice.binding)));
        }
        candidates
            .into_iter()
            .min_by_key(|row| row.0)
            .map(|(_, name, body, binding)| (name, body, binding))
            .ok_or(Error::Parameters)
    }
}

impl<'a> Catalog<'a> {
    /// Select an eligible recipient before resolving any paths. A configured
    /// default may fall back, but an explicit model must match exactly.
    /// The resolver must return canonical absolute paths on the service host
    /// without reading the proposed input files. Recheck before each use.
    ///
    /// # Errors
    /// Refuses stale or unconnected models, ambiguous aliases, unknown paths,
    /// invalid sessions and a destination that replaces one of the sources.
    pub fn media(
        &self,
        input: Input,
        options: &Options<'_>,
        policies: &Policies,
        mut resolve: impl FnMut(&Path, Access) -> Result<PathBuf, Error>,
    ) -> Result<Plan<'a>, Error> {
        self.location.check()?;
        if !options.session.starts_with("ses") || !super::super::segment(options.session) {
            return Err(Error::Parameters);
        }
        let (model, body, binding) = self.recipient(options, &input, policies)?;
        let root = Path::new(self.location.directory());
        let file =
            |path: &Path| Target::file(path, root, options.worktree).map_err(|_| Error::Parameters);
        let output = resolve(
            &root.join(input.output().unwrap_or(options.default_path)),
            Access::Output,
        )?;
        let target = file(&output)?;
        let mut sources = Vec::new();
        let mut paths = Vec::new();
        for (role, path) in input.references() {
            let path = resolve(&root.join(path), Access::Reference)?;
            if path == output {
                return Err(Error::Parameters);
            }
            let target = file(&path)?;
            paths.push(json!({"role":role.field(),"path":path}));
            sources.push(Source { role, path, target });
        }
        let record = json!({"session":options.session,"project":self.location.project()["id"],
            "directory":root,"worktree":options.worktree.map(|p|p.to_str().ok_or(Error::Parameters)).transpose()?,
            "model":model,"account":binding,"body":body,"tool":input.kind().action(),
            "input":input.value(),"sources":paths,"output":output});
        Ok(Plan {
            location: self.location.clone(),
            input,
            model,
            sources,
            output,
            target,
            record,
        })
    }
}

impl Plan<'_> {
    /// Private record for approval and recovery. Includes the prompt, paths,
    /// model reference and connection identity. Never log the record.
    #[must_use]
    pub fn record(&self) -> &Value {
        &self.record
    }

    #[must_use]
    pub fn output(&self) -> &Path {
        &self.output
    }

    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }

    #[must_use]
    pub fn checks(&self) -> Vec<Check<'_>> {
        let mut checks = vec![Check {
            action: self.input.kind().action(),
            resource: Resource::Literal(&self.model),
            remember: None,
        }];
        for source in &self.sources {
            checks.extend(source.target.checks("read"));
        }
        checks.extend(self.target.checks("edit"));
        checks
    }
}
