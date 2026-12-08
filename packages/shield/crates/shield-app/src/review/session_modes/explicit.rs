//! Project-bound session modes for explicit access policy.
use super::{Confirmation, Context, Error, Mode, Path, Value, activity, fields, json, requested};
use crate::review::{clock, files, session_grants as grants};

fn effect(mode: Mode) -> &'static str {
    match mode {
        Mode::Default => {
            "Ordinary explicit-policy Asks use the host or Shield's exact-request review."
        }
        Mode::DenyAsks => "Ordinary explicit-policy Asks are refused without a prompt.",
        Mode::AllowAsks => {
            "Ordinary modeled policy Asks can run without a Shield prompt. Denies, missing evidence, protected operations and host sandbox restrictions still apply."
        }
        Mode::AllowAll => {
            "Ordinary modeled policy Asks and Denies can run without a Shield prompt. Fixed protections, required evidence and the host sandbox still apply."
        }
    }
}

fn view(context: &Context, agent: &str, reference: Option<&str>, mode: Mode) -> Value {
    let (active, reason) = activity(context);
    json!({
        "session_ref": reference, "agent": agent, "mode": mode.as_str(),
        "active": active, "reason": reason, "effect": effect(mode),
        "ends": "when the session ends or its reference expires", "policy_contract": "explicit",
    })
}

pub(super) fn current(state: &crate::review::model::State, agent: &str, session: &str) -> Mode {
    let authority = grants::Authority::with_base(state, None);
    let key = grants::session_key(agent, session);
    grants::mode_record(state, &authority, &key, clock::best_effort_ms())
        .map_or(Mode::Default, |row| row.mode)
}

pub(super) fn show(context: &Context, args: &Value) -> Result<Value, Error> {
    let state = grants::store(context)?.read_checkpoint()?;
    state.check(context)?;
    let authority = grants::Authority::with_base(&state, None);
    let now = clock::now_ms()?;
    if let Some(reference) = args["session_ref"].as_str() {
        let (key, session) = grants::policy_target(&state, context, &authority, reference, now)?;
        let mode = grants::mode_record(&state, &authority, &key, now)
            .map_or(Mode::Default, |row| row.mode);
        return Ok(view(context, &session.agent, Some(reference), mode));
    }
    if args.get("session_ref").is_some() {
        return Err(Error::Invalid("session_ref must be a string"));
    }
    let agent = context.agent.as_deref().ok_or(Error::Invalid(
        "session_unavailable: pass a native session_ref",
    ))?;
    let session = context
        .session_id
        .as_deref()
        .filter(|session| !session.is_empty())
        .ok_or(Error::Invalid(
            "session_unavailable: pass a native session_ref",
        ))?;
    grants::registration(&state, agent)?;
    let key = grants::session_key(agent, session);
    let entry = grants::mode_record(&state, &authority, &key, now);
    Ok(view(
        context,
        agent,
        entry.map(|row| row.session.reference.as_str()),
        entry.map_or(Mode::Default, |row| row.mode),
    ))
}

/// What a loosening form binds: the project, policy source and the mode
/// transition the person saw, so a changed state needs a fresh answer.
fn review_binding(
    state: &crate::review::model::State,
    base: &str,
    current: Option<&grants::ModeRecord>,
) -> Value {
    json!({"project":state.project_id,"base":base,"transition":current.map(|entry| &entry.revision)})
}

pub(super) fn confirmation(context: &Context, args: &Value) -> Result<Option<Confirmation>, Error> {
    let mode = requested(args)?;
    let reference = grants::policy_reference(context, args)?;
    let root = Path::new(&context.project_root);
    let base = files::plan_key(root)?;
    grants::store(context)?.inspect_checkpoint(context, &|| Ok(()), |state| {
        state.check_operations()?;
        let authority = grants::Authority::with_base(state, None);
        let now = clock::now_ms()?;
        let (key, session) = grants::policy_target(state, context, &authority, &reference, now)?;
        let current = grants::mode_record(state, &authority, &key, now);
        let previous = current.map_or(Mode::Default, |entry| entry.mode);
        if !mode.loosens_from(previous) {
            return Ok(None);
        }
        let host = crate::agents::find(&session.agent).map_or(session.agent.as_str(), |adapter| adapter.spec().label);
        Ok(Some(Confirmation {
            message: format!(
                "Switch this {host} conversation from {} to {}?\n\nProject: {}\nConversation: {}\nSession reference: {}\n\n{}\n\nThe mode applies until this conversation ends or its Shield session reference expires.",
                previous.as_str(), mode.as_str(), json!(context.project_root), json!(session.session_id),
                json!(reference), effect(mode),
            ),
            arguments: Some(json!({"session_ref":reference, "mode":mode,
                "_mode_review":review_binding(state, &base, current)})),
        }))
    })
}

pub(super) fn set(context: &Context, args: &Value, confirmed: bool) -> Result<Value, Error> {
    if confirmed {
        fields(args, &["session_ref", "mode", "_mode_review"])?;
    } else {
        fields(args, &["session_ref", "mode"])?;
    }
    let mode = requested(args)?;
    let reference = grants::policy_reference(context, args)?;
    let root = Path::new(&context.project_root);
    grants::store(context)?.update_checkpoint(context, &|| Ok(()), |state| {
        state.check_operations()?;
        if !crate::review::uses_explicit_policy(root) {
            return Err(Error::StaleSnapshot);
        }
        let authority = grants::Authority::with_base(state, None);
        let now = clock::now_ms()?;
        let (key, mut session) =
            grants::policy_target(state, context, &authority, &reference, now)?;
        let current = grants::mode_record(state, &authority, &key, now);
        let previous = current.map_or(Mode::Default, |entry| entry.mode);
        if confirmed {
            if args["_mode_review"] != review_binding(state, &files::plan_key(root)?, current) {
                return Err(Error::StaleSnapshot);
            }
        } else if mode.loosens_from(previous) {
            return Err(Error::ApprovalRequired);
        }
        if previous != mode {
            session.registration = grants::registration(state, &session.agent)?;
            let revision = state.id("session-mode");
            // Keep a revision for Default so a mode round trip invalidates
            // outstanding approvals for the earlier transition.
            state.session_grants.modes.insert(
                key,
                grants::ModeRecord {
                    session: session.clone(),
                    mode,
                    revision,
                },
            );
            let event = state.event(
                "session_mode_changed",
                context,
                json!({"session_ref":reference}),
                Value::Null,
                json!({"previous_mode":previous.as_str(),"mode":mode.as_str()}),
            );
            state.record(event);
        }
        let mut result = view(context, &session.agent, Some(&reference), mode);
        result["previous_mode"] = json!(previous.as_str());
        Ok(result)
    })
}
