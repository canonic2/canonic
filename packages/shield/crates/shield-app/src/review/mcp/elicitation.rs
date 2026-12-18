//! Installed-pack questions and inactive proposals bound to the active revision.
use super::{
    Checkpoint, Connection, Context, Error, PackUpdatePlan, changes, fields, packs, required,
};
use canonic_mcp_kit::elicitation::{Form, Request};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
mod guided;
pub(crate) use guided::Question;

pub(crate) struct PackQuestion {
    pub(crate) tool: &'static str,
    pub(crate) needs_input: bool,
    pub(crate) question: Request,
    arguments: Value,
    revision: String,
    selector: String,
    installation: Option<packs::installation::Installation>,
    overrides: BTreeMap<String, String>,
    replay: Option<changes::Input>,
}

impl PackQuestion {
    pub(crate) fn prepare(context: &Context, tool: &str, args: &Value) -> Result<Self, Error> {
        if tool == "pack_add" {
            return Self::installation(context, args);
        }
        if tool == "pack_update" {
            return Self::update(context, args);
        }
        Self::configuration(context, args)
    }

    fn update(context: &Context, args: &Value) -> Result<Self, Error> {
        Self::update_with(
            context,
            args,
            |reference| PackUpdatePlan::update(context, reference),
            |error| error,
        )
    }

    pub(crate) fn update_with<E>(
        context: &Context,
        args: &Value,
        capture: impl FnOnce(Option<&str>) -> Result<PackUpdatePlan, E>,
        error: impl Fn(Error) -> E,
    ) -> Result<Self, E> {
        fields(
            args,
            &["reference", "references", "idempotency_key", "agent_reason"],
        )
        .map_err(&error)?;
        let selected = crate::review::batch::extract_targets(
            args,
            "reference",
            "references",
            crate::review::batch::MAX_REVIEW_ITEMS,
        )
        .map_err(&error)?;
        let mut proposal = json!({
            "agent_reason": "Pack review prepared through guided MCP input; final approval required."
        });
        match &selected {
            None => {
                proposal["change"] = json!({"kind":"pack_update"});
            }
            Some((refs, _)) if refs.len() == 1 => {
                proposal["change"] = json!({"kind":"pack_update","reference":refs[0]});
            }
            Some((refs, _)) => {
                let changes: Vec<Value> = refs
                    .iter()
                    .map(|reference| json!({"kind":"pack_update","reference":reference}))
                    .collect();
                proposal["changes"] = json!(changes);
            }
        }
        for key in ["idempotency_key", "agent_reason"] {
            if let Some(value) = args.get(key) {
                proposal[key] = value.clone();
            }
        }
        let input: changes::Input = serde_json::from_value(proposal)
            .map_err(|_| error(Error::Invalid("invalid pack update arguments")))?;
        if changes::applied_retry(context, &input).map_err(&error)? {
            return Ok(Self {
                tool: "pack_update",
                needs_input: false,
                question: question(json!({}), &[], "Return the retained update receipt")
                    .map_err(&error)?,
                arguments: args.clone(),
                revision: String::new(),
                selector: String::new(),
                installation: None,
                overrides: BTreeMap::new(),
                replay: Some(input),
            });
        }
        let installation = match &selected {
            None => capture(None)?,
            Some((refs, false)) => capture(Some(&refs[0]))?,
            Some((refs, true)) => PackUpdatePlan::update_many(context, refs).map_err(&error)?,
        };
        Self::captured("pack_update", args, installation, "updated packs").map_err(error)
    }

    fn configuration(context: &Context, args: &Value) -> Result<Self, Error> {
        configuration_fields(args)?;
        let reference = required(args, "reference")?;
        if args
            .get("layer")
            .is_some_and(|layer| ![json!("project"), json!("local")].contains(layer))
        {
            return Err(Error::Invalid("choose project or local layer"));
        }
        let installed = packs::installed(context, reference)?;
        if args.get("settings").is_none() && discovers_executables(&installed["artifact"]) {
            let installation = packs::installation::Installation::discover(context, reference)?;
            return Self::captured(
                "pack_configure",
                args,
                installation,
                "discovered executables",
            );
        }
        let all_names: Vec<Value> = installed["artifact"]["settings"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, _)| json!(name))
            .collect();
        let names = match args.get("settings") {
            Some(value) => value
                .as_array()
                .ok_or(Error::Invalid("select setting names"))?,
            None => &all_names,
        };
        if names.len() > 16 || (args.get("settings").is_some() && names.is_empty()) {
            return Err(Error::Invalid("select 1-16 settings"));
        }
        let mut properties = json!({});
        let mut seen = BTreeSet::new();
        for name in names {
            let name = name
                .as_str()
                .ok_or(Error::Invalid("invalid setting name"))?;
            if !seen.insert(name) {
                return Err(Error::Invalid("duplicate setting name"));
            }
            let declaration = installed["artifact"]["settings"].get(name).ok_or(
                Error::Invalid("unknown setting; inspect pack_list for this installed pack's setting definitions"),
            )?;
            properties[name] = field(declaration, None, name)?;
        }
        let mut names = names.clone();
        let mut overrides = BTreeMap::new();
        if args.get("settings").is_none() {
            use crate::policy::resolution::targets::Kind;
            let artifact = serde_json::to_string(&installed["artifact"])
                .map_err(|_| Error::Invalid("pack artifact missing"))?;
            for target in crate::policy::override_targets(&artifact)? {
                let mut key = format!("override_{}", overrides.len());
                while properties.get(&key).is_some() {
                    key.push('_');
                }
                let mut choices = vec!["keep", "default", "off"];
                if matches!(target.kind, Kind::Rule { .. }) {
                    choices.extend(["allow", "ask", "deny"]);
                }
                if matches!(target.kind, Kind::Rule { unmet: true } | Kind::Precondition) {
                    choices.extend(["unmet-ask", "unmet-deny"]);
                }
                properties[&key] = json!({"type":"string","enum":choices,
                    "title":format!("Rule override: {}", target.id),
                    "description":format!("{}. keep preserves the current override; default uses the pack's decision.", target.detail)});
                names.push(json!(key));
                overrides.insert(key, target.id);
            }
        }
        if names.len() > 16 {
            return Err(Error::Invalid(
                "guided configuration supports at most 16 fields; select settings or use direct edits",
            ));
        }
        let question = question(
            properties,
            &names,
            &format!(
                "Choose settings for {reference} ({} layer). This prepares a proposal; final approval is separate. Do not enter credentials.",
                args["layer"].as_str().unwrap_or("project")
            ),
        )?;
        Ok(Self {
            tool: "pack_configure",
            needs_input: !names.is_empty(),
            question,
            arguments: args.clone(),
            revision: required(&installed, "policy_revision")?.into(),
            selector: required(&installed["pack"], "selector")?.into(),
            installation: None,
            overrides,
            replay: None,
        })
    }

    fn installation(context: &Context, args: &Value) -> Result<Self, Error> {
        fields(args, &["reference", "settings", "set", "packs", "layer"])?;
        let selections: Vec<packs::installation::Selection> = if let Some(packs) = args.get("packs")
        {
            if ["reference", "settings", "set"]
                .iter()
                .any(|key| args.get(key).is_some())
            {
                return Err(Error::Invalid(
                    "supply reference or packs, without mixing selection fields",
                ));
            }
            serde_json::from_value(packs.clone())
                .map_err(|_| Error::Invalid("invalid pack selections"))?
        } else {
            required(args, "reference")?;
            let mut selection = args.clone();
            selection
                .as_object_mut()
                .ok_or(Error::Invalid("invalid selection"))?
                .remove("layer");
            vec![
                serde_json::from_value(selection)
                    .map_err(|_| Error::Invalid("invalid pack selection"))?,
            ]
        };
        if args
            .get("layer")
            .is_some_and(|layer| ![json!("project"), json!("local")].contains(layer))
        {
            return Err(Error::Invalid("choose project or local layer"));
        }
        let installation = packs::installation::Installation::prepare(
            context,
            &selections,
            args["layer"] == "local",
        )?;
        Self::captured(
            "pack_add",
            args,
            installation,
            &selections
                .iter()
                .map(|s| s.reference.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        )
    }

    fn captured(
        tool: &'static str,
        args: &Value,
        installation: packs::installation::Installation,
        title: &str,
    ) -> Result<Self, Error> {
        if installation.settings.len() > 16 {
            return Err(Error::Invalid(if tool == "pack_update" {
                "update needs more than 16 settings; use shield pack update in the terminal"
            } else {
                "installation needs more than 16 settings; supply typed values or use shield pack add in the terminal"
            }));
        }
        let mut properties = json!({});
        let mut names = Vec::new();
        for setting in &installation.settings {
            properties[&setting.key] =
                field(&setting.declaration, Some(&setting.pack), &setting.name)?;
            names.push(json!(setting.key));
        }
        let question = question(
            properties,
            &names,
            &format!(
                "Choose settings for {} ({} layer). This prepares one proposal; final approval is separate. Do not enter credentials.",
                title,
                args["layer"].as_str().unwrap_or("project")
            ),
        )?;
        Ok(Self {
            tool,
            needs_input: !names.is_empty(),
            question,
            arguments: args.clone(),
            revision: installation.revision.clone(),
            selector: String::new(),
            installation: Some(installation),
            overrides: BTreeMap::new(),
            replay: None,
        })
    }

    pub(crate) fn propose(
        &self,
        context: &Context,
        connection: &Connection,
        values: &Value,
        key: &str,
        checkpoint: Checkpoint<'_>,
    ) -> Value {
        let result: Result<Value, Error> = (|| {
            checkpoint()?;
            connection.ensure_owner(context)?;
            if let Some(input) = &self.replay {
                let mut views = connection
                    .views
                    .lock()
                    .map_err(|_| Error::Invalid("connection state invalid"))?;
                return super::propose_input(context, &mut views, input, checkpoint);
            }
            let mut proposal = json!({
                "idempotency_key":key,
                "agent_reason":"Pack review prepared through guided MCP input; final approval required."
            });
            if self.tool == "pack_update"
                || (self.tool == "pack_configure" && self.arguments.get("settings").is_none())
            {
                if let Some(key) = self.arguments.get("idempotency_key") {
                    proposal["idempotency_key"] = key.clone();
                } else if self.tool == "pack_update"
                    && !self.needs_input
                    && let Some(fields) = proposal.as_object_mut()
                {
                    fields.remove("idempotency_key");
                }
                if let Some(reason) = self.arguments.get("agent_reason") {
                    proposal["agent_reason"] = reason.clone();
                }
            }
            if let Some(installation) = &self.installation {
                if installation.changes.len() == 1 {
                    proposal["change"] = installation.changes[0].clone();
                } else {
                    proposal["changes"] = json!(installation.changes);
                }
            } else {
                proposal["change"] = self.configuration_change(values)?;
            }
            // A bare guided configure on a pack without settings is an
            // unchanged inspection, rather than an invalid empty edit.
            if self.installation.is_none()
                && ["set", "override", "clear_override"].iter().all(|key| {
                    proposal["change"][key].as_object().map_or_else(
                        || {
                            proposal["change"][key]
                                .as_array()
                                .is_some_and(Vec::is_empty)
                        },
                        serde_json::Map::is_empty,
                    )
                })
            {
                let installed = packs::installed(context, &self.selector)?;
                if installed["policy_revision"] != self.revision {
                    return Err(Error::StaleSnapshot);
                }
                return Ok(
                    json!({"unchanged":true,"committed":false,"policy_revision":self.revision}),
                );
            }
            let mut input: changes::Input = serde_json::from_value(proposal)
                .map_err(|_| Error::Invalid("invalid pack settings answer"))?;
            input.expected_policy_revision = Some(self.revision.clone());
            input.prepared = self
                .installation
                .as_ref()
                .map(|installation| installation.complete(values))
                .transpose()?;
            let mut views = connection
                .views
                .lock()
                .map_err(|_| Error::Invalid("connection state invalid"))?;
            super::propose_input(context, &mut views, &input, checkpoint)
        })();
        match result {
            Err(Error::StaleSnapshot) => super::refused(
                context,
                "stale_revision",
                &format!(
                    "Policy or review context changed. Call {} again so the user can re-answer; do not reuse old answers",
                    self.tool
                ),
                Some(self.tool),
            ),
            result => super::result_envelope(context, "policy_propose", result.map_err(Into::into)),
        }
    }

    fn configuration_change(&self, values: &Value) -> Result<Value, Error> {
        let mut settings = values.clone();
        let mut overrides = json!({});
        let mut clear = Vec::new();
        for (key, rule) in &self.overrides {
            let value = settings
                .as_object_mut()
                .and_then(|settings| settings.remove(key))
                .ok_or(Error::Invalid("answer every rule override"))?;
            match value.as_str() {
                Some("keep") => {}
                Some("default") => clear.push(json!(rule)),
                Some("off" | "allow" | "ask" | "deny") => overrides[rule] = value,
                Some("unmet-ask") => overrides[rule] = json!({"on_unmet":"ask"}),
                Some("unmet-deny") => overrides[rule] = json!({"on_unmet":"deny"}),
                _ => return Err(Error::Invalid("invalid rule override choice")),
            }
        }
        let mut change = json!({"kind":"pack_configure","reference":self.selector,"set":settings,
            "override":overrides,"clear_override":clear});
        if let Some(layer) = self.arguments.get("layer") {
            change["layer"] = layer.clone();
        }
        Ok(change)
    }
}

fn discovers_executables(artifact: &Value) -> bool {
    artifact["settings"].as_object().is_some_and(|settings| {
        settings
            .values()
            .any(|declaration| declaration.get("discover").is_some())
    })
}

fn configuration_fields(args: &Value) -> Result<(), Error> {
    fields(
        args,
        &[
            "reference",
            "settings",
            "layer",
            "idempotency_key",
            "agent_reason",
        ],
    )?;
    let mut metadata = json!({});
    for key in ["idempotency_key", "agent_reason"] {
        if let Some(value) = args.get(key) {
            metadata[key] = value.clone();
        }
    }
    let metadata: changes::Input =
        serde_json::from_value(metadata).map_err(|_| Error::Invalid("invalid proposal fields"))?;
    changes::validate_input(&metadata)?;
    if args.get("settings").is_some()
        && ["idempotency_key", "agent_reason"]
            .iter()
            .any(|key| args.get(key).is_some())
    {
        return Err(Error::Invalid(
            "setting forms do not accept proposal metadata",
        ));
    }
    Ok(())
}

/// A form field for one setting, titled like the terminal question:
/// `pack: group · name`, leaving out the parts that are absent.
fn field(declaration: &Value, pack: Option<&str>, name: &str) -> Result<Value, Error> {
    let mut field = match declaration["type"].as_str() {
        Some("choice") => json!({"type":"string","enum":declaration["values"]}),
        Some("boolean") => json!({"type":"boolean"}),
        Some("string" | "path") => json!({"type":"string","minLength":1,"maxLength":4096}),
        Some("list") if declaration["items"]["type"] == "choice" => json!({
                    "type":"array","items":{"type":"string","enum":declaration["items"]["values"]},
                    "minItems":declaration["min_items"].as_u64().unwrap_or(1),
                    "maxItems":declaration["max_items"].as_u64().unwrap_or(256)}),
        _ => {
            return Err(Error::Invalid(
                "setting cannot be represented as an MCP form; use shield pack add or shield pack configure in the terminal",
            ));
        }
    };
    let setting = match declaration["group"].as_str() {
        Some(group) => format!("{group} · {name}"),
        None => name.to_owned(),
    };
    field["title"] = json!(match pack {
        Some(pack) => format!("{pack}: {setting}"),
        None => setting,
    });
    field["description"] = declaration["description"].clone();
    // Defaults are deliberately omitted: every selected field needs an explicit answer.
    Ok(field)
}

fn question(properties: Value, names: &[Value], message: &str) -> Result<Request, Error> {
    let mut schema = json!({"type":"object","required":names});
    schema["properties"] = properties;
    let form = Form::new(schema)
        .map_err(|_| Error::Invalid("pack settings exceed the supported MCP form contract"))?;
    Request::form(message, form).map_err(|_| Error::Invalid("cannot construct pack settings form"))
}

#[cfg(test)]
mod tests {
    use super::field;
    use serde_json::json;

    #[test]
    fn setting_fields_are_titled_like_the_terminal_question() {
        let grouped = json!({"type":"string","group":"Acme tools","description":"Tool"});
        let plain = json!({"type":"string","description":"Tool"});
        let title =
            |declaration, pack| field(declaration, pack, "selection").unwrap()["title"].clone();
        assert_eq!(
            title(&grouped, Some("acme/c")),
            "acme/c: Acme tools · selection"
        );
        assert_eq!(title(&plain, Some("acme/c")), "acme/c: selection");
        assert_eq!(title(&grouped, None), "Acme tools · selection");
        assert_eq!(title(&plain, None), "selection");
    }
}
