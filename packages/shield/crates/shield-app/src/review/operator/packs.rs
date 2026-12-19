//! Interactive pack selection, setup questions and confirmed CLI changes.
pub(super) mod setup;
use super::{
    state,
    terminal::{Step, Terminal},
};
use crate::{
    policy,
    review::{
        Context, Error, batch,
        inspection::Settings,
        packs::{
            add_layer, bind, prepare_add_unconfigured as prepare_add, prepare_configure,
            prepare_remove_many, prepare_remove_many_local, prepare_update_many, rebuild, unbind,
        },
    },
};
use serde_json::{Value, json};

pub(super) fn add(
    context: &Context,
    references: &[String],
    set: &[String],
    defaults: bool,
    local: bool,
    json_mode: bool,
) -> Result<Value, Error> {
    let references = batch::validate_items(references, batch::MAX_REVIEW_ITEMS)?;
    if references.len() > 1 && !set.is_empty() {
        return Err(Error::Invalid(
            "--set applies to a single pack; omit --set when adding multiple packs",
        ));
    }
    let mut tty = Terminal::required(json_mode)?;
    let label = if references.len() == 1 {
        references[0].clone()
    } else {
        format!("{} packs ({})", references.len(), references.join(", "))
    };
    tty.progress(&format!("Resolving {label} and its dependencies…"))?;
    let (mut before, base) = crate::review::project::load_prepared(context)?;
    let edits = setup::Edits {
        set,
        local,
        ..setup::Edits::default()
    };
    let (candidate, meta, target) = if references.len() == 1 {
        let reference = &references[0];
        let (candidate, meta) = prepare_add(context, &before, reference, local)?;
        let target = (!set.is_empty())
            .then(|| crate::review::packs::addition_selection(&meta, &before.settings, reference))
            .transpose()?;
        (candidate, meta, target)
    } else {
        let original = before.candidates["project"].clone();
        let original_meta = before.operator.clone();
        let mut seen = std::collections::BTreeSet::new();
        for reference in &references {
            let (candidate, metadata) = prepare_add(context, &before, reference, false)?;
            let rows = metadata["installed"]
                .as_array()
                .ok_or(Error::Invalid("installed packs missing"))?;
            let index =
                crate::review::packs::addition_selection(&metadata, &before.settings, reference)?;
            let selector = rows[index]["selector"]
                .as_str()
                .ok_or(Error::Invalid("pack selector missing"))?
                .to_owned();
            if !seen.insert(selector) {
                return Err(Error::Invalid("select each pack only once"));
            }
            before.candidates.insert("project".into(), candidate);
            before.operator = metadata;
        }
        let candidate = before
            .candidates
            .insert("project".into(), original)
            .ok_or(Error::Invalid("project candidate missing"))?;
        let metadata = std::mem::replace(&mut before.operator, original_meta);
        let (candidate, meta) = add_layer(&before, candidate, metadata, local)?;
        (candidate, meta, None)
    };
    let project = crate::review::project::root(context);
    let (added, kinds) = added_selections(&before, &candidate, &meta)?;
    // The defaults-or-customize page appears only when a newly added pack has
    // an optional setting to customize; `--defaults` skips it. Required
    // settings are asked on either route.
    let asks = !defaults && kinds.optional;
    let mut choice = "defaults".to_owned();
    let (candidate, meta) = loop {
        if asks {
            choice = setup_choice(&mut tty, &label, !set.is_empty(), kinds.required, &choice)?;
        }
        let plan = Setup {
            customize: if choice == "customize" { &added } else { &[] },
            earlier: asks,
        };
        match settle(
            &mut tty,
            &project,
            candidate.clone(),
            meta.clone(),
            &edits,
            target,
            &plan,
        )? {
            Step::Done(settled) => break settled,
            Step::Back if asks => {}
            Step::Back => return Err(Error::Cancelled),
        }
    };
    finish(context, &before, candidate, meta, &mut tty, &base)
}

/// The first page of a guided add: keep pack defaults or customize settings.
/// Escape here cancels.
fn setup_choice(
    tty: &mut Terminal,
    reference: &str,
    supplied: bool,
    required: bool,
    current: &str,
) -> Result<String, Error> {
    let mut context = "How would you like to set up this pack?\n\
        You will review permissions before anything is installed."
        .to_owned();
    if supplied {
        context.push_str("\nValues you supplied are kept.");
    }
    tty.choose_step(
        &format!("{reference} settings"),
        &context,
        &[
            (
                "defaults",
                "Use pack defaults",
                if required {
                    "Answer only required settings, then review permissions"
                } else {
                    "Skip settings and review permissions"
                },
            ),
            (
                "customize",
                "Customize settings",
                "Choose the answers for this project",
            ),
        ],
        current,
        false,
    )?
    .or_cancel()
}

/// Which kinds of setting the newly added selections declare.
#[derive(Default)]
struct Declared {
    /// A setting the defaults route leaves unasked.
    optional: bool,
    /// A required setting without a default, asked on either route.
    required: bool,
}

/// Indices of the selections this addition brings in, with settings to ask
/// about: rows whose selector the project did not have before.
fn added_selections(
    before: &crate::review::model::State,
    candidate: &Value,
    meta: &Value,
) -> Result<(Vec<usize>, Declared), Error> {
    let known = crate::review::project::metadata(before);
    let known = known["installed"].as_array().map_or(&[][..], Vec::as_slice);
    let artifacts: Vec<String> = serde_json::from_value(candidate["packs"].clone())
        .map_err(|_| Error::Invalid("pack artifacts missing"))?;
    let rows = meta["installed"]
        .as_array()
        .ok_or(Error::Invalid("installed packs missing"))?;
    let mut added = Vec::new();
    let mut declared = Declared::default();
    for (index, row) in rows.iter().enumerate() {
        if known.iter().any(|old| old["selector"] == row["selector"]) {
            continue;
        }
        let declarations = policy::declarations(&artifacts[index])?;
        for declaration in declarations.values() {
            if declaration.required() {
                declared.required |= declaration.default.is_none();
            } else {
                declared.optional = true;
            }
        }
        if !declarations.is_empty() {
            added.push(index);
        }
    }
    Ok((added, declared))
}

/// Change one installed selection's setting values and rule overrides: the
/// command-line edits when given, otherwise the guided walk.
pub(super) fn configure(
    context: &Context,
    reference: &str,
    edits: &setup::Edits<'_>,
    json_mode: bool,
) -> Result<Value, Error> {
    let mut tty = Terminal::required(json_mode)?;
    let (before, base) = crate::review::project::load_prepared(context)?;
    let project = crate::review::project::root(context);
    let (candidate, meta) = prepare_configure(&before, reference, |artifact, settings| {
        if !edits.is_empty() {
            return settings.edit(edits.local, |binding| {
                setup::apply(artifact, binding, edits)
            });
        }
        let scope = crate::review::packs::discovery::Scope::for_candidate(
            &project,
            &before.candidates["project"],
        )?;
        if crate::review::packs::discovery::settings(artifact, settings, &scope)? {
            return Ok(());
        }
        let id = policy::Pack::from_retained_yaml(artifact)?.id().to_owned();
        let mut navigation = setup::Navigation::default();
        let mut resume = false;
        // Setup questions, then rule overrides; going back from the override
        // list returns to the walk's last step.
        loop {
            let options = setup::Options {
                scope: setup::Walk::All,
                local: edits.local,
                earlier: false,
                resume,
            };
            if setup::walk(
                &mut tty,
                &project,
                &id,
                artifact,
                settings,
                options,
                &mut navigation,
            )? == Step::Back
            {
                return Err(Error::Cancelled);
            }
            let questions = navigation.has_questions();
            let mut step = Step::Done(());
            settings.edit(edits.local, |binding| {
                step = setup::walk_overrides(&mut tty, artifact, binding, questions)?;
                Ok(())
            })?;
            match step {
                Step::Done(()) => return Ok(()),
                Step::Back if questions => resume = true,
                Step::Back => return Err(Error::Cancelled),
            }
        }
    })?;
    finish(context, &before, candidate, meta, &mut tty, &base)
}

/// [`settle`] for a command whose first step is pack setup, such as update or
/// init's pack questions: going back from the first question cancels.
pub(super) fn settle_first(
    tty: &mut Terminal,
    project: &std::path::Path,
    candidate: Value,
    meta: Value,
) -> Result<(Value, Value), Error> {
    settle(
        tty,
        project,
        candidate,
        meta,
        &setup::Edits::default(),
        None,
        &Setup::default(),
    )?
    .or_cancel()
}

/// How [`settle`] walks the captured closure.
#[derive(Default)]
struct Setup<'a> {
    /// Selections the operator chose to customize: every unset setting is
    /// asked, after an offer to copy compatible answers from an installed
    /// pack. Other selections are asked only for missing required values.
    customize: &'a [usize],
    /// A page comes before the walk, so going back from its first step
    /// returns [`Step::Back`] labeled as back rather than cancel.
    earlier: bool,
}

/// Apply explicit settings to the named selection and ask for the settings
/// `plan` selects in the captured closure.
#[expect(
    clippy::too_many_lines,
    reason = "One staged dependency walk owns cross-pack Back navigation until a single atomic bind"
)]
fn settle(
    tty: &mut Terminal,
    project: &std::path::Path,
    candidate: Value,
    mut meta: Value,
    edits: &setup::Edits<'_>,
    target: Option<usize>,
    plan: &Setup<'_>,
) -> Result<Step<(Value, Value)>, Error> {
    struct Visit {
        base: Settings,
        result: Option<Settings>,
        navigation: setup::Navigation,
        /// Installed packs with compatible answers to offer, by pack ID.
        offers: Vec<(String, Vec<(String, Value)>)>,
        /// The copy offer was answered for this visit.
        offered: bool,
    }
    let artifacts: Vec<String> = serde_json::from_value(candidate["packs"].clone())
        .map_err(|_| Error::Invalid("pack artifacts missing"))?;
    let scope = crate::review::packs::discovery::Scope::for_candidate(project, &candidate)?;
    let rows = meta["installed"]
        .as_array_mut()
        .ok_or(Error::Invalid("installed packs missing"))?;
    let mut visited: Vec<Option<Visit>> = (0..rows.len()).map(|_| None).collect();
    // Selections walked interactively, in order; going back pops one.
    let mut walked: Vec<usize> = Vec::new();
    let mut resume = false;
    let mut index = 0;
    while index < rows.len() {
        if Some(index) != target && policy::declarations(&artifacts[index])?.is_empty() {
            index += 1;
            continue;
        }
        let row = &rows[index];
        let local = row["layer"] == "local";
        let customize = plan.customize.contains(&index);
        let visit = match &mut visited[index] {
            Some(visit) => visit,
            slot => {
                let mut base = crate::review::inspection::selection_settings(&candidate, index)?;
                if Some(index) == target {
                    base.edit(edits.local || local, |binding| {
                        setup::apply(&artifacts[index], binding, edits)
                    })?;
                }
                crate::review::packs::discovery::settings(&artifacts[index], &mut base, &scope)?;
                let mut offers = Vec::new();
                if customize {
                    for source in (0..rows.len()).filter(|i| !plan.customize.contains(i)) {
                        let theirs =
                            crate::review::inspection::selection_settings(&candidate, source)?;
                        let values =
                            setup::reusable(&artifacts[index], &base, &artifacts[source], &theirs)?;
                        if !values.is_empty() {
                            let id = rows[source]["id"].as_str().unwrap_or_default();
                            offers.push((id.to_owned(), values));
                        }
                    }
                }
                slot.insert(Visit {
                    base,
                    result: None,
                    navigation: setup::Navigation::default(),
                    offers,
                    offered: false,
                })
            }
        };
        let id = row["id"].as_str().unwrap_or_default().to_owned();
        let earlier = plan.earlier || !walked.is_empty();
        if !visit.offered && !visit.offers.is_empty() {
            match offer(tty, &id, &visit.offers, earlier)? {
                Step::Done(chosen) => {
                    match chosen.and_then(|i| visit.offers.get(i)) {
                        Some((source, values)) => visit.navigation.copy(source, values),
                        None => visit.navigation.copy("", &[]),
                    }
                    visit.offered = true;
                }
                Step::Back => match walked.pop() {
                    Some(previous) => {
                        index = previous;
                        resume = true;
                        continue;
                    }
                    None => return Ok(Step::Back),
                },
            }
        }
        // The missing-question scope and new bindings both start from the
        // values before the walk, including explicit and discovered settings.
        let mut settings = visit.base.clone();
        let options = setup::Options {
            scope: if customize {
                setup::Walk::Unconfigured
            } else {
                setup::Walk::Missing
            },
            local: local || (Some(index) == target && edits.local),
            earlier: earlier || visit.offered,
            resume,
        };
        match setup::walk(
            tty,
            project,
            &id,
            &artifacts[index],
            &mut settings,
            options,
            &mut visit.navigation,
        )? {
            Step::Done(()) => {
                if visit.navigation.has_questions() || visit.offered {
                    walked.push(index);
                }
                visit.result = Some(settings);
                index += 1;
                resume = false;
            }
            // Going back from the first question shows the copy offer again.
            Step::Back if visit.offered => {
                visit.offered = false;
                resume = false;
            }
            Step::Back => match walked.pop() {
                Some(previous) => {
                    index = previous;
                    resume = true;
                }
                None => return Ok(Step::Back),
            },
        }
    }
    let mut changed = false;
    for (index, visit) in visited.into_iter().enumerate() {
        let Some(settings) = visit.and_then(|visit| visit.result) else {
            continue;
        };
        if settings != crate::review::inspection::selection_settings(&candidate, index)? {
            bind(&mut rows[index], &settings);
            changed = true;
        }
    }
    if !changed {
        return Ok(Step::Done((candidate, meta)));
    }
    let candidate = rebuild(&candidate, rows, &artifacts, None)?;
    unbind(rows);
    Ok(Step::Done((candidate, meta)))
}

/// Offer to copy compatible answers from installed packs into `pack`. Copying
/// is never the default: Enter keeps answers separate. Returns the chosen
/// offer's index, or `None` to choose separately.
fn offer(
    tty: &mut Terminal,
    pack: &str,
    offers: &[(String, Vec<(String, Value)>)],
    back: bool,
) -> Result<Step<Option<usize>>, Error> {
    let ids: Vec<String> = (0..offers.len()).map(|i| i.to_string()).collect();
    let labels: Vec<(String, String)> = offers
        .iter()
        .map(|(source, values)| {
            let names: Vec<&str> = values.iter().map(|(name, _)| name.as_str()).collect();
            (format!("Use {source} answers"), names.join(", "))
        })
        .collect();
    let mut rows = vec![(
        "separate",
        "Choose separately",
        "Answer each setting for this pack",
    )];
    rows.extend(
        ids.iter()
            .zip(&labels)
            .map(|(id, (label, detail))| (id.as_str(), label.as_str(), detail.as_str())),
    );
    let context = match offers {
        [(source, values)] => format!(
            "Use the same answers as {source}?\n{} compatible {} can be copied. You review them next and answer the rest.",
            values.len(),
            if values.len() == 1 {
                "answer"
            } else {
                "answers"
            },
        ),
        _ => "Use the same answers as an installed pack?\n\
            Copied answers are shown for review next; you answer the rest."
            .to_owned(),
    };
    Ok(
        match tty.choose_step(
            &format!("{pack} settings"),
            &context,
            &rows,
            "separate",
            back,
        )? {
            Step::Done(id) => Step::Done(id.parse().ok()),
            Step::Back => Step::Back,
        },
    )
}

pub(super) fn remove(
    context: &Context,
    references: &[String],
    local: bool,
    json_mode: bool,
) -> Result<Value, Error> {
    let references = batch::validate_items(references, batch::MAX_REVIEW_ITEMS)?;
    let mut tty = Terminal::required(json_mode)?;
    let (before, base) = crate::review::project::load_prepared(context)?;
    let (candidate, meta) = if local {
        prepare_remove_many_local(&before, &references)?
    } else {
        prepare_remove_many(&before, &references)?
    };
    finish(context, &before, candidate, meta, &mut tty, &base)
}
pub(super) fn update(
    context: &Context,
    references: &[String],
    json_mode: bool,
) -> Result<Value, Error> {
    let references = if references.is_empty() {
        Vec::new()
    } else {
        batch::validate_items(references, batch::MAX_REVIEW_ITEMS)?
    };
    let mut tty = Terminal::required(json_mode)?;
    let (before, base) = crate::review::project::load_prepared(context)?;
    tty.progress("Checking for newer releases…")?;
    let (candidate, meta) = prepare_update_many(context, &before, &references)?;
    let (candidate, meta) = settle_first(
        &mut tty,
        &crate::review::project::root(context),
        candidate,
        meta,
    )?;
    let mut value = finish(context, &before, candidate, meta, &mut tty, &base)?;
    if value["unchanged"] == true {
        crate::review::packs::explain_unchanged_update(
            context,
            &before,
            &references,
            "run shield pack update with its reference and @version",
            &mut value,
        );
    }
    Ok(value)
}
fn finish(
    context: &Context,
    before: &crate::review::model::State,
    candidate: Value,
    meta: Value,
    tty: &mut Terminal,
    base: &crate::configuration::Evaluator,
) -> Result<Value, Error> {
    if candidate == before.candidates["project"] && meta == crate::review::project::metadata(before)
    {
        return Ok(
            json!({"committed":false,"unchanged":true,"policy_revision":before.policy_revision}),
        );
    }
    state::write_reviewed(context, before, candidate, meta, tty, base)
}
