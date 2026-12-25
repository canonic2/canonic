//! Native session-context capture and revision-locked reusable grant handoff.
use super::{
    Context, Conversation, Error, Record, Value, hash, json, registration, scope, session_key,
    store,
};
use crate::policy::Request;

/// Observational capture: existing contexts need neither a lock nor a write.
fn capture(context: &Context) -> Result<Option<(String, bool)>, Error> {
    let Some(agent) = context
        .agent
        .as_deref()
        .filter(|a| crate::agents::find(a).is_some())
    else {
        return Ok(None);
    };
    let Some(session) = context
        .session_id
        .as_deref()
        .filter(|s| !s.is_empty() && s.len() <= 4096 && !s.contains('\0'))
    else {
        return Ok(None);
    };
    let now = super::super::clock::now_ms()?;
    let key = session_key(agent, session);
    let store = store(context)?;
    let state = store.read_checkpoint()?;
    state.check(context)?;
    state.check_operations()?;
    if registration(&state, agent).is_err() {
        return Ok(None);
    }
    let existing = |state: &super::State, key: &str| {
        state
            .session_grants
            .contexts
            .get(key)
            .filter(|session| {
                now < session.created.saturating_add(super::RETAIN)
                    && super::Authority::with_base(state, None).context_matches(key, session)
            })
            .map(|session| session.reference.clone())
    };
    if let Some(reference) = existing(&state, &key) {
        return Ok(Some((reference, false)));
    }
    let mut captured = None;
    // Context capture uses the checkpoint-only writer, so it can reuse a
    // reference captured by another hook without preparing policy.
    store.transition_handoff(
        context,
        |state| {
            state.check_operations()?;
            let Ok(registration) = registration(state, agent) else {
                return Ok((Value::Null, false));
            };
            if let Some(reference) = existing(state, &key) {
                captured = Some(reference);
                return Ok((Value::Null, false));
            }
            state.session_grants.compact(now);
            if state.session_grants.contexts.len() >= 256 {
                return Ok((Value::Null, false));
            }
            let record = Conversation {
                reference: format!(
                    "session-{}",
                    hash(&json!([state.project_id, key, now, state.sequence]))
                ),
                agent: agent.into(),
                session_id: session.into(),
                registration,
                created: now,
            };
            captured = Some(record.reference.clone());
            state.session_grants.contexts.insert(key, record);
            Ok((Value::Null, true))
        },
        |_| (),
    )?;
    Ok(captured.map(|reference| (reference, true)))
}

/// Capture a reference from trusted native or enrolled MCP host context.
pub(crate) fn capture_reference(context: &Context) -> Result<Option<String>, Error> {
    Ok(capture(context)?.map(|(reference, _)| reference))
}

/// Called only by the registered native transport, after ordinary protection checks.
pub(crate) fn handoff(
    context: &Context,
    receipt: &mut Value,
    original: Option<&Value>,
) -> Result<(), Error> {
    let eligible = eligible(receipt, original);
    let offer_ordinary = eligible && ordinary_offer(receipt);
    // Capture the reference for inspection even when this request cannot use
    // an ordinary grant. A Deny has its own recovery and is never an Ask offer.
    if let Ok(Some((reference, first_lookup_missed))) = capture(context) {
        let offer_hint = offer_ordinary && (first_lookup_missed || receipt["decision"] == "ask");
        receipt["session_context"] =
            json!({"session_ref":reference,"consumer":context.agent,"offer_hint":offer_hint});
        if offer_hint {
            receipt["session_context"]["next_action"] = json!(
                "For repeated eligible Ask decisions, inspect session_grant_show and propose a bounded batch or argv family. An ordinary grant covers Ask only. The user confirms session_grant_approve."
            );
        }
    }
    if receipt["decision"] == "allow" {
        return Ok(());
    }
    if !eligible {
        return Ok(());
    }
    let Some(agent) = context
        .agent
        .as_deref()
        .filter(|a| crate::agents::find(a).is_some())
    else {
        return Ok(());
    };
    let Some(session) = context.session_id.as_deref().filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    handoff_session(context, receipt, agent, session)
}

fn ordinary_offer(receipt: &Value) -> bool {
    matches!(
        (receipt["code"].as_str(), receipt["decision"].as_str()),
        (Some("policy-allow"), Some("allow")) | (Some("approval-required"), Some("ask"))
    ) && literal_operations(receipt).is_some_and(|operations| {
        operations.iter().all(|op| {
            op["decision"] == "allow"
                || (op["decision"] == "ask"
                    && op["policy_request"].is_null()
                    && !failed_requirements(op))
        }) && (receipt["decision"] == "allow"
            || operations.iter().any(|op| op["decision"] == "ask"))
    })
}

fn literal_operations(receipt: &Value) -> Option<&[Value]> {
    let operations = receipt["_shell_analysis"]["operations"].as_array()?;
    (!operations.is_empty()
        && operations.len() <= 256
        && operations.iter().any(|op| op["coverage"] == "literal-argv")
        && operations.iter().all(|op| {
            matches!(
                op["coverage"].as_str(),
                Some(
                    "literal-argv" | "literal-command-environment" | "checked-command-environment"
                )
            )
        }))
    .then_some(operations.as_slice())
}

fn failed_requirements(operation: &Value) -> bool {
    operation["evaluation"]["evaluation"]["requirement_checks"]
        .as_array()
        .is_some_and(|checks| {
            checks
                .iter()
                .any(|c| c["applied"] != false && c["status"] != "met")
        })
}

fn eligible(receipt: &Value, original: Option<&Value>) -> bool {
    !(!["approval-required", "policy-deny", "policy-allow"]
        .iter()
        .any(|c| receipt["code"] == *c)
        || receipt["fixed_protection"] == true
        // Git that may replace the policy files needs a one-time approval
        // whose form warns about it; a reusable grant would repeat it unseen.
        || receipt["policy_change"] == true
        || receipt["protected_path"].is_string()
        || receipt["_outside_grant_boundary"] == true
        || !["single-literal-invocation", "structured-literal-operations"]
            .iter()
            .any(|c| receipt["_shell_analysis"]["coverage"] == *c)
        || original.and_then(Value::as_object).is_none_or(|o| {
            o.keys().any(|k| {
                ![
                    "command",
                    "description",
                    "justification",
                    "workdir",
                    "timeout",
                    "timeout_ms",
                    "yield_time_ms",
                    "max_output_tokens",
                    "max_output_chars",
                ]
                .contains(&k.as_str())
            })
        }))
}

fn handoff_session(
    context: &Context,
    receipt: &mut Value,
    agent: &str,
    session: &str,
) -> Result<(), Error> {
    let now = super::super::clock::now_ms()?;
    let key = session_key(agent, session);
    let store = store(context)?;
    let Some(operations) = literal_operations(receipt) else {
        return Ok(());
    };
    let top = &receipt["_observation"]["evaluation"];
    let explanation = top.get("explanation").unwrap_or(&top["evaluation"]);
    // A source-level refusal cannot be covered by argv-only selectors.
    if explanation["matches"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|m| {
            m["applied"] != false && m["decision"] == "deny" && m.get("operation_ref").is_none()
        })
    {
        return Ok(());
    }
    let covered=store.inspect_checkpoint(context,&||Ok(()),|state| {
        state.check_operations()?;
        let authority=super::Authority::capture(state);
        let ids=state.session_grants.sessions.get(&key).map_or(&[][..],Vec::as_slice);
        let mut candidates:Vec<&Record>=ids.iter().filter_map(|id|state.session_grants.records.get(id))
            .filter(|r|r.policy.is_none() && r.effective_with(&authority,now)=="active").collect();
        candidates.sort_by_key(|r|(!r.overrides.as_array().is_none_or(Vec::is_empty),r.grant.as_ref().map(|g|g.expires),&r.id));
        let prepared=candidates.iter().map(|r|scope::prepare(&r.scope)).collect::<Result<Vec<_>,_>>()?;
        let mut selected=std::collections::BTreeMap::<String,Value>::new();
        for operation in operations {
            if operation["coverage"] != "literal-argv" {
                if operation["decision"] != "allow" {return Ok(None);}
                continue;
            }
            if operation["decision"]=="allow" {continue;}
            if failed_requirements(operation) {return Ok(None);}
            let Some(assignments)=crate::shell::literal_command_assignments(operations,operation,false) else {return Ok(None);};
            let request:Request=serde_json::from_value(operation["request"].clone()).map_err(|_|Error::Invalid("unsupported_scope: operation context unavailable"))?;
            // Remapped argv/file consumers need their own selector binding;
            // the written argv alone cannot describe their effective context.
            if !operation["policy_request"].is_null() {return Ok(None);}
            if !std::path::Path::new(&request.cwd).starts_with(&context.project_root) {return Ok(None);}
            // Never share an outer project's authorization with a nested enrollment.
            if std::path::Path::new(&request.cwd).ancestors().take_while(|p|*p!=std::path::Path::new(&context.project_root))
                .any(crate::layout::is_project){return Ok(None);}
            let mut found=None;
            for (candidate,prepared) in candidates.iter().zip(&prepared) {
                let Some(grant)=&candidate.grant else{continue;};
                if !grant.clock.valid(candidate.duration*1000)? {continue;}
                if operation["decision"]=="deny" && !scope::covered_denies(&candidate.override_evidence,&operation["evaluation"]["evaluation"]) {continue;}
                if !scope::matches(prepared,&request,&assignments)? {continue;}
                let (Some(unit),Some(start),Some(end))=(operation["source_unit"].as_u64(),operation["span"]["start"].as_u64(),operation["span"]["end"].as_u64()) else{return Ok(None);};
                found=Some(json!({"grant_id":grant.id,"approval_id":grant.approval,"operation_refs":[format!("shell:{unit}:{start}-{end}")],"override_denies":if operation["decision"]=="deny"{candidate.overrides.clone()}else{json!([])}}));break;
            }
            let Some(found)=found else{return Ok(None);};
            let id=found["grant_id"].as_str().ok_or(Error::Invalid("grant identity unavailable"))?.to_owned();
            if let Some(previous)=selected.get_mut(&id) {
                previous["operation_refs"].as_array_mut().ok_or(Error::Invalid("grant references unavailable"))?.push(found["operation_refs"][0].clone());
                if !found["override_denies"].as_array().is_none_or(Vec::is_empty) {previous["override_denies"]=found["override_denies"].clone();}
            }else{selected.insert(id,found);}
        }
        Ok((!selected.is_empty()).then(||json!({"kind":"session_grant","grants":selected.into_values().collect::<Vec<_>>()})))
    })?;
    if let Some(authorization) = covered {
        receipt["authorization"] = authorization;
        receipt["disposition"] = json!("allowed");
        // The grant decided the request, not the agent's default mode.
        receipt["mode"] = receipt["_session_mode"].clone();
        receipt["mode_reason"] = Value::Null;
    }
    Ok(())
}
