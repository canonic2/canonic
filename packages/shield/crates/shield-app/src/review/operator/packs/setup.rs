//! Pack variable values and rule overrides for one selection: the guided walk,
//! command-line edits and their parsing. Values are only proposed here; the
//! ordinary review and confirmation activate them.
use super::super::terminal::{Step, Terminal};
use crate::{
    policy::{self, model::settings::Declaration},
    review::Error,
    review::inspection::Settings,
};
use serde_json::Value;
use std::{collections::BTreeMap, fmt::Write, path::Path};
mod overrides;
mod questions;
pub(in crate::review::operator) use overrides::walk as walk_overrides;

pub(in crate::review::operator) use crate::review::packs::settings::{Edits, apply};

/// Which settings the guided walk asks for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::review::operator) enum Walk {
    /// Every declared setting whose question applies, in declaration order.
    All,
    /// Every applicable setting without a value, such as when customizing a
    /// new pack: explicit and discovered values are kept without asking.
    Unconfigured,
    /// Only required settings that have no value.
    Missing,
}

/// How one selection's walk runs.
#[derive(Clone, Copy)]
pub(in crate::review::operator) struct Options {
    pub(in crate::review::operator) scope: Walk,
    /// Save every answer on this machine without asking where.
    pub(in crate::review::operator) local: bool,
    /// A step comes before this walk, so Escape on its first question goes back.
    pub(in crate::review::operator) earlier: bool,
    /// Return to the last step of a completed walk.
    pub(in crate::review::operator) resume: bool,
}

/// Answers and the questions actually reached in this selection's walk.
#[derive(Default)]
pub(in crate::review::operator) struct Navigation {
    answers: Answers,
    history: Vec<usize>,
    /// Answers copied from another selection, by setting, with that
    /// selection's ID. The walk skips their questions and the review names
    /// their source until the operator answers them again.
    copied: BTreeMap<String, String>,
}

impl Navigation {
    pub(in crate::review::operator) fn has_questions(&self) -> bool {
        !self.history.is_empty() || !self.copied.is_empty()
    }

    /// Replace any copied answers with `values` from the selection `source`.
    pub(in crate::review::operator) fn copy(&mut self, source: &str, values: &[(String, Value)]) {
        for name in std::mem::take(&mut self.copied).into_keys() {
            self.answers.remove(&name);
        }
        for (name, value) in values {
            self.answers.insert(name.clone(), Some(value.clone()));
            self.copied.insert(name.clone(), source.to_owned());
        }
    }
}

/// Where the walk is.
#[derive(Clone, Copy)]
enum Stage {
    Questions,
    Review,
    Place,
}

/// Ask a selection's setup questions in the order the pack declares its
/// variables, review the answers, then choose where they are saved. Escape goes
/// back one step with answers kept; on the first step the walk returns
/// [`Step::Back`]. Nothing is bound until the last step is answered.
#[expect(
    clippy::too_many_lines,
    reason = "One state machine retains Back navigation and defers binding until the last step"
)]
pub(in crate::review::operator) fn walk(
    tty: &mut Terminal,
    project: &Path,
    pack: &str,
    artifact: &str,
    settings: &mut Settings,
    options: Options,
    navigation: &mut Navigation,
) -> Result<Step<()>, Error> {
    let flow = Flow::new(artifact, settings.effective().settings, options.scope)?;
    let Navigation {
        answers,
        history,
        copied,
    } = navigation;
    let mut next = 0;
    let mut stage = Stage::Questions;
    if options.resume {
        if history.is_empty() && copied.is_empty() {
            return Ok(Step::Back);
        }
        // Land on the last step this walk shows.
        next = flow.declarations.len();
        stage = if reviews(history, copied) {
            Stage::Review
        } else if options.scope == Walk::All
            && !options.local
            && asks_place(settings, &flow.declarations, answers)
        {
            Stage::Place
        } else {
            next = history.pop().unwrap_or_default();
            Stage::Questions
        };
    } else {
        history.clear();
    }
    loop {
        stage = match stage {
            Stage::Questions => {
                while next < flow.declarations.len() {
                    let (name, declaration) = &flow.declarations[next];
                    let asks = flow.asks(name, declaration, answers);
                    if asks && !copied.contains_key(name) {
                        break;
                    }
                    if !asks {
                        answers.remove(name);
                        copied.remove(name);
                    }
                    next += 1;
                }
                let Some((name, declaration)) = flow.declarations.get(next) else {
                    stage = Stage::Review;
                    continue;
                };
                let position = history.len() + 1;
                let later = flow.declarations[next + 1..]
                    .iter()
                    .filter(|(n, d)| !copied.contains_key(n) && flow.asks(n, d, answers))
                    .count();
                let known = questions::Known {
                    current: flow.current.get(name),
                    answered: answers.get(name),
                    back: options.earlier || !history.is_empty(),
                    progress: Some((position, position + later)),
                };
                match questions::ask(tty, project, pack, name, declaration, &known)? {
                    Step::Done(answer) => {
                        answers.insert(name.clone(), answer);
                        history.push(next);
                        next += 1;
                    }
                    Step::Back => match history.pop() {
                        Some(previous) => next = previous,
                        None => return Ok(Step::Back),
                    },
                }
                Stage::Questions
            }
            Stage::Review if !reviews(history, copied) => Stage::Place,
            Stage::Review => {
                let reviewed = flow.review(tty, project, pack, answers, copied)?;
                // Editing an earlier answer can add or remove later questions.
                history.clear();
                history.extend(flow.declarations.iter().enumerate().filter_map(
                    |(index, (name, _))| {
                        (answers.contains_key(name) && !copied.contains_key(name)).then_some(index)
                    },
                ));
                match reviewed {
                    Step::Done(()) => Stage::Place,
                    Step::Back => match history.pop() {
                        Some(previous) => {
                            next = previous;
                            Stage::Questions
                        }
                        // Only copied answers: go back before the copy.
                        None => return Ok(Step::Back),
                    },
                }
            }
            Stage::Place if answers.is_empty() => return Ok(Step::Done(())),
            Stage::Place => {
                let place = if options.local {
                    Step::Done(Place::Local)
                } else if options.scope != Walk::All {
                    // Adding a pack places answers as --local chose.
                    Step::Done(Place::Suggested)
                } else {
                    placement(tty, settings, &flow.declarations, answers)?
                };
                match place {
                    Step::Done(place) => {
                        bind_answers(settings, &flow.declarations, answers, place)?;
                        return Ok(Step::Done(()));
                    }
                    Step::Back if reviews(history, copied) => Stage::Review,
                    Step::Back => match history.pop() {
                        Some(previous) => {
                            next = previous;
                            Stage::Questions
                        }
                        None => return Ok(Step::Back),
                    },
                }
            }
        };
    }
}

/// Values another installed selection binds that this selection can take as
/// they are: the same setting name and type, a value this selection's
/// declaration accepts and that differs from its own default, for a setting it
/// has no value for yet. Settings the source leaves to its default are never
/// copied, so this selection keeps its own default.
pub(in crate::review::operator) fn reusable(
    artifact: &str,
    settings: &Settings,
    source_artifact: &str,
    source: &Settings,
) -> Result<Vec<(String, Value)>, Error> {
    let source_declarations = policy::declarations(source_artifact)?;
    let current = settings.effective().settings;
    let values = source.effective().settings;
    Ok(policy::ordered_declarations(artifact)?
        .into_iter()
        .filter(|(name, _)| !current.contains_key(name))
        .filter_map(|(name, declaration)| {
            let theirs = source_declarations.get(&name)?;
            let value = declaration.normalize(values.get(&name)?);
            (theirs.kind == declaration.kind
                && declaration.check(&value).is_ok()
                && declaration.default.as_ref() != Some(&value))
            .then_some((name, value))
        })
        .collect())
}

/// Whether the walk shows its answer review: two or more questions were asked,
/// or answers were copied, which the operator always sees before continuing.
fn reviews(history: &[usize], copied: &BTreeMap<String, String>) -> bool {
    history.len() >= 2 || !copied.is_empty()
}

/// Bind every answer in the layer `place` chooses for it.
fn bind_answers(
    settings: &mut Settings,
    declarations: &[(String, Declaration)],
    answers: &Answers,
    place: Place,
) -> Result<(), Error> {
    for (name, declaration) in declarations {
        let Some(answer) = answers.get(name) else {
            continue;
        };
        let local = answer.is_some()
            && (declaration.executable_paths()
                || match place {
                    Place::Suggested => suggests_local(settings, name, declaration),
                    Place::Project => false,
                    Place::Local => true,
                });
        settings.edit(local, |binding| {
            match answer {
                Some(value) => binding.settings.insert(name.clone(), value.clone()),
                None => binding.settings.remove(name),
            };
            Ok(())
        })?;
        // A project value, or no value, replaces any personal one.
        if (!local || answer.is_none())
            && let Some(overlay) = settings.local.as_mut()
        {
            overlay.settings.remove(name);
            overlay.unset.retain(|n| n != name);
        }
    }
    Ok(())
}

/// Answers by variable; `None` leaves a variable unset.
type Answers = BTreeMap<String, Option<Value>>;

struct Flow {
    declarations: Vec<(String, Declaration)>,
    current: BTreeMap<String, Value>,
    scope: Walk,
}

impl Flow {
    /// Read saved values in their declared shape, as resolution does: a list
    /// item saved alone, before the variable became a list, is a one-item list.
    fn new(
        artifact: &str,
        mut current: BTreeMap<String, Value>,
        scope: Walk,
    ) -> Result<Self, Error> {
        let declarations = policy::ordered_declarations(artifact)?;
        for (name, declaration) in &declarations {
            if let Some(value) = current.get_mut(name) {
                *value = declaration.normalize(value);
            }
        }
        Ok(Self {
            declarations,
            current,
            scope,
        })
    }

    /// Whether this walk asks the variable now: in scope, and its question
    /// applies.
    fn asks(&self, name: &str, declaration: &Declaration, answers: &Answers) -> bool {
        let in_scope = match self.scope {
            Walk::All => true,
            // Values supplied before this walk stay unasked until the person
            // edits one in Review. That answer then belongs to navigation and
            // must survive both earlier edits and Back.
            Walk::Unconfigured => !self.current.contains_key(name) || answers.contains_key(name),
            Walk::Missing => declaration.required() && !self.current.contains_key(name),
        };
        in_scope && self.applies(declaration, answers)
    }

    /// Whether every `ask_when` test holds for the effective values: the
    /// answers so far, current values where unanswered, and otherwise the
    /// pack default an unbound setting inherits.
    fn applies(&self, declaration: &Declaration, answers: &Answers) -> bool {
        let tests = declaration
            .setup
            .as_ref()
            .and_then(|s| s.ask_when.as_deref())
            .unwrap_or_default();
        tests.iter().all(|test| {
            let setting = test.setting();
            let value = match answers.get(setting) {
                Some(answer) => answer.as_ref(),
                None => self.current.get(setting),
            }
            .or_else(|| {
                self.declarations
                    .iter()
                    .find(|(name, _)| name == setting)
                    .and_then(|(_, declaration)| declaration.default.as_ref())
            });
            test.holds(value)
        })
    }

    /// Show every applicable setting with its effective value and where it
    /// comes from; choosing one asks it again and re-checks the questions
    /// after it, asking those that now apply and dropping the rest. Escape
    /// here returns to the last question; Escape in a re-asked question
    /// returns here.
    fn review(
        &self,
        tty: &mut Terminal,
        project: &Path,
        pack: &str,
        answers: &mut Answers,
        copied: &mut BTreeMap<String, String>,
    ) -> Result<Step<()>, Error> {
        loop {
            let (choices, kept) = self.review_rows(answers, copied);
            let rows: Vec<(&str, &str, &str)> = choices
                .iter()
                .map(|(id, label, detail)| (id.as_str(), label.as_str(), detail.as_str()))
                .collect();
            let context =
                format!("Choose a setting to change it, or continue to permission review.{kept}");
            let title = format!("{pack} · Review settings");
            let Step::Done(chosen) = tty.choose_step(&title, &context, &rows, "save", true)? else {
                return Ok(Step::Back);
            };
            if chosen == "save" {
                return Ok(Step::Done(()));
            }
            let Some(position) = self.declarations.iter().position(|(n, _)| *n == chosen) else {
                continue;
            };
            let (name, declaration) = &self.declarations[position];
            let known = questions::Known {
                current: self.current.get(name),
                answered: answers.get(name),
                back: true,
                progress: None,
            };
            let Step::Done(answer) = questions::ask(tty, project, pack, name, declaration, &known)?
            else {
                continue;
            };
            answers.insert(name.clone(), answer);
            copied.remove(name);
            for (later, declaration) in &self.declarations[position + 1..] {
                match (
                    self.asks(later, declaration, answers),
                    answers.contains_key(later),
                ) {
                    (true, false) => {
                        let known = questions::Known {
                            current: self.current.get(later),
                            answered: None,
                            back: true,
                            progress: None,
                        };
                        // Going back from a newly applicable question leaves it unanswered.
                        if let Step::Done(answer) =
                            questions::ask(tty, project, pack, later, declaration, &known)?
                        {
                            answers.insert(later.clone(), answer);
                        }
                    }
                    (false, true) => {
                        answers.remove(later);
                        copied.remove(later);
                    }
                    _ => {}
                }
            }
        }
    }

    /// The review's rows, after its continue row: each applicable setting's
    /// effective value and origin. Current values whose question no longer
    /// applies are listed in the returned context instead.
    fn review_rows(
        &self,
        answers: &Answers,
        copied: &BTreeMap<String, String>,
    ) -> (Vec<(String, String, String)>, String) {
        let mut rows = vec![(
            "save".to_owned(),
            "Review permissions".to_owned(),
            "Nothing changes until you confirm them".to_owned(),
        )];
        let mut kept = String::new();
        for (name, declaration) in &self.declarations {
            let detail = if let Some(answer) = answers.get(name) {
                let origin = copied.get(name).map_or_else(
                    || "your choice".to_owned(),
                    |source| format!("from {source}"),
                );
                questions::describe(declaration, answer.as_ref(), &origin)
            } else if !self.applies(declaration, answers) {
                if let Some(value) = self.current.get(name) {
                    let _ = write!(
                        kept,
                        "\n{name} keeps {} because its question does not apply.",
                        policy::model::settings::render(value)
                    );
                }
                continue;
            } else {
                questions::describe(declaration, self.current.get(name), "already set")
            };
            rows.push((name.clone(), name.clone(), detail));
        }
        (rows, kept)
    }
}

/// Where the walk saves its answers.
#[derive(Clone, Copy)]
enum Place {
    /// Each value in its current layer, otherwise the layer its pack suggests.
    Suggested,
    Project,
    Local,
}

/// One question for shareable answers. Executable path lists always stay local.
fn placement(
    tty: &mut Terminal,
    settings: &Settings,
    declarations: &[(String, Declaration)],
    answers: &Answers,
) -> Result<Step<Place>, Error> {
    if !asks_place(settings, declarations, answers) {
        return Ok(Step::Done(Place::Project));
    }
    let executable_paths = declarations.iter().any(|(name, declaration)| {
        declaration.executable_paths() && answers.get(name).is_some_and(Option::is_some)
    });
    let local: Vec<&str> = declarations
        .iter()
        .filter(|(name, d)| {
            answers.get(name).is_some_and(Option::is_some) && suggests_local(settings, name, d)
        })
        .map(|(name, _)| name.as_str())
        .collect();
    let suggested = if local.is_empty() {
        "Every value shared with the project".to_owned()
    } else {
        format!("In the local layer: {}", local.join(", "))
    };
    let (prompt, description, share) = if executable_paths {
        (
            "Where to save the other answers",
            "Executable path lists use config.local.yml. Git ignore rules control what Git includes by default.",
            "Share the other answers with the project",
        )
    } else {
        (
            "Where to save these answers",
            "Shared values use config.yml. Local values use config.local.yml. Git ignore rules control what Git includes by default.",
            "All shared with the project",
        )
    };
    let chosen = tty.choose_step(
        prompt,
        description,
        &[
            ("suggested", "As the pack suggests", &suggested),
            ("project", share, "config.yml, shared with the team"),
            (
                "local",
                "All in the local layer",
                "config.local.yml, in this checkout",
            ),
        ],
        "suggested",
        true,
    )?;
    let Step::Done(chosen) = chosen else {
        return Ok(Step::Back);
    };
    Ok(Step::Done(match chosen.as_str() {
        "project" => Place::Project,
        "local" => Place::Local,
        _ => Place::Suggested,
    }))
}

/// Whether the save-location question has a choice to offer.
fn asks_place(
    settings: &Settings,
    declarations: &[(String, Declaration)],
    answers: &Answers,
) -> bool {
    settings.local.is_some()
        && declarations.iter().any(|(name, declaration)| {
            !declaration.executable_paths() && answers.get(name).is_some_and(Option::is_some)
        })
}

fn suggests_local(settings: &Settings, name: &str, declaration: &Declaration) -> bool {
    let current = settings.layer(name);
    declaration.executable_paths()
        || current == "local"
        || (current != "project" && declaration.layer() == policy::model::settings::Layer::Local)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sharing_guided_answers_keeps_executable_paths_local() {
        let declarations: Vec<(String, Declaration)> = serde_json::from_value(json!([
            ["tools", {"type":"list","description":"Tool paths","layer":"local",
                "items":{"type":"string"},"discover":[{"path_search":"tool"}]}],
            ["region", {"type":"string","description":"Region"}],
        ]))
        .unwrap();
        let mut settings = Settings {
            shared: policy::Binding::default(),
            local: Some(crate::configuration::layers::Overlay::default()),
        };
        let paths = json!([crate::test_support::absolute("/opt/acme/bin/tool")]);
        let mut answers = Answers::from([("tools".into(), Some(paths.clone()))]);
        assert!(!asks_place(&settings, &declarations, &answers));
        answers.insert("region".into(), Some(json!("development")));
        assert!(asks_place(&settings, &declarations, &answers));
        bind_answers(&mut settings, &declarations, &answers, Place::Project).unwrap();
        assert!(!settings.shared.settings.contains_key("tools"));
        assert_eq!(settings.shared.settings["region"], "development");
        let local = settings.local.unwrap();
        assert_eq!(local.settings["tools"], paths);
        assert!(!local.settings.contains_key("region"));
    }

    fn pack(id: &str, settings: &Value) -> String {
        json!({"schema_version":2,"kind":"pack","id":id,"version":"0.1.0",
            "description":"Acme pack","license":"UNLICENSED","maintainers":["Acme"],"engines":{"shield":"*"},
            "capabilities":["structured-rules-v1","argument-rules-v1","settings-v1"],
            "settings":settings,
            "rules":[{"id":"status","decision":"allow","conditions":{"domain":"argv",
                "executable":"git","arguments":{"kind":"exact","values":["status"]}}}]})
        .to_string()
    }

    fn bound(values: &Value) -> Settings {
        let mut settings = Settings {
            shared: policy::Binding::default(),
            local: None,
        };
        settings.shared.settings = serde_json::from_value(values.clone()).unwrap();
        settings
    }

    #[test]
    fn only_compatible_bound_values_that_change_the_effective_value_are_reusable() {
        let source = pack(
            "acme/git",
            &json!({
                "branches":{"type":"list","description":"Protected","items":{"type":"string"},"default":["main"]},
                "hooks":{"type":"boolean","description":"Hooks","default":false},
                "history":{"type":"choice","description":"History","values":["allow","ask","deny"]},
                "mode":{"type":"choice","description":"Mode","values":["fast","safe"]},
                "push":{"type":"choice","description":"Push","values":["allow","ask"]},
                "region":{"type":"string","description":"Region"},
                "remotes":{"type":"list","description":"Remotes","items":{"type":"string"}},
            }),
        );
        let target = pack(
            "acme/gate",
            &json!({
                "branches":{"type":"list","description":"Protected","items":{"type":"string"},"default":["main"]},
                "hooks":{"type":"boolean","description":"Hooks","default":false},
                "history":{"type":"choice","description":"History","values":["allow","ask"]},
                "mode":{"type":"string","description":"Mode"},
                "push":{"type":"choice","description":"Push","values":["allow","ask"],"default":"ask"},
                "region":{"type":"string","description":"Region"},
                "remotes":{"type":"list","description":"Remotes","items":{"type":"string"}},
                "unrelated":{"type":"string","description":"Only in the target"},
            }),
        );
        let theirs = bound(&json!({
            // A lone item saved before the setting became a list reads as a list.
            "branches":"release",
            "hooks":true,
            // The target does not accept this choice.
            "history":"deny",
            // Same name, different type.
            "mode":"safe",
            // The target's own default: copying it would freeze the default.
            "push":"ask",
            // The target already has a value, which wins.
            "region":"eu-west-1",
        }));
        let ours = bound(&json!({"region":"us-east-1"}));
        let values: BTreeMap<String, Value> = reusable(&target, &ours, &source, &theirs)
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(
            values,
            BTreeMap::from([
                ("branches".into(), json!(["release"])),
                ("hooks".into(), json!(true)),
            ])
        );
        // Settings the source leaves to its defaults offer nothing.
        assert_eq!(
            reusable(&target, &ours, &source, &bound(&json!({}))).unwrap(),
            Vec::<(String, Value)>::new()
        );
    }

    #[test]
    fn copied_answers_are_replaced_whole_and_name_their_source_in_review() {
        let target = pack(
            "acme/gate",
            &json!({
                "branches":{"type":"list","description":"Protected","items":{"type":"string"},"default":["main"]},
                "hooks":{"type":"boolean","description":"Hooks","default":false},
                "history":{"type":"choice","description":"History","values":["allow","ask"],"default":"allow"},
                "region":{"type":"string","description":"Region"},
            }),
        );
        let mut navigation = Navigation::default();
        navigation.copy(
            "acme/git",
            &[
                ("branches".into(), json!(["release"])),
                ("hooks".into(), json!(true)),
            ],
        );
        assert!(navigation.has_questions());
        // Choosing a different source drops every earlier copy.
        navigation.copy("acme/hub", &[("hooks".into(), json!(true))]);
        assert!(!navigation.answers.contains_key("branches"));
        navigation
            .answers
            .insert("history".into(), Some(json!("ask")));
        let flow = Flow::new(
            &target,
            BTreeMap::from([("region".into(), json!("eu-west-1"))]),
            Walk::Unconfigured,
        )
        .unwrap();
        let (rows, kept) = flow.review_rows(&navigation.answers, &navigation.copied);
        let detail = |name: &str| {
            rows.iter()
                .find(|(id, _, _)| id == name)
                .map(|(_, _, detail)| detail.as_str())
                .unwrap()
        };
        assert_eq!(rows[0].1, "Review permissions");
        assert_eq!(detail("branches"), "main · pack default");
        assert_eq!(detail("hooks"), "true · from acme/hub");
        assert_eq!(detail("history"), "ask · your choice");
        assert_eq!(detail("region"), "eu-west-1 · already set");
        assert_eq!(kept, "");
        // Clearing the copy leaves only the operator's own answers.
        navigation.copy("", &[]);
        assert!(navigation.copied.is_empty());
        assert_eq!(navigation.answers.len(), 1);
    }

    #[test]
    fn customizing_asks_unset_settings_and_conditions_read_inherited_defaults() {
        let target = pack(
            "acme/gate",
            &json!({
                "history":{"type":"choice","description":"History","values":["allow","ask"],"default":"ask"},
                "reason":{"type":"string","description":"Why history asks",
                    "setup":{"ask_when":[{"setting":"history","equals":"ask"}]}},
                "region":{"type":"string","description":"Region"},
                "token":{"type":"string","description":"Token","required":true},
            }),
        );
        let declaration = |flow: &Flow, name: &str| {
            flow.declarations
                .iter()
                .find(|(n, _)| n == name)
                .unwrap()
                .1
                .clone()
        };
        let current = BTreeMap::from([("region".into(), json!("eu-west-1"))]);
        let customize = Flow::new(&target, current.clone(), Walk::Unconfigured).unwrap();
        let missing = Flow::new(&target, current, Walk::Missing).unwrap();
        let none = Answers::new();
        // An unbound `history` inherits `ask`, so the dependent question applies.
        let reason = declaration(&customize, "reason");
        assert!(customize.asks("reason", &reason, &none));
        // Choosing `allow` removes it; choosing the inherited row keeps it.
        let allow = Answers::from([("history".into(), Some(json!("allow")))]);
        assert!(!customize.asks("reason", &reason, &allow));
        let inherit = Answers::from([("history".into(), None)]);
        assert!(customize.asks("reason", &reason, &inherit));
        // A value already set is kept without asking on either route.
        let region = declaration(&customize, "region");
        assert!(!customize.asks("region", &region, &none));
        // Once edited in Review, an explicit value belongs to navigation too:
        // changing an earlier answer or going Back must not discard that edit.
        let revised = Answers::from([("region".into(), Some(json!("ap-south-1")))]);
        assert!(customize.asks("region", &region, &revised));
        // The defaults route asks only required settings without a value.
        assert!(!missing.asks("reason", &reason, &none));
        let token = declaration(&missing, "token");
        assert!(missing.asks("token", &token, &none));
        assert!(customize.asks("token", &token, &none));
    }

    #[test]
    fn a_list_item_saved_alone_shows_the_same_dependent_questions_as_a_list() {
        let pack = json!({"schema_version":2,"kind":"pack","id":"acme/build","version":"0.1.0",
            "description":"Acme build","license":"UNLICENSED","maintainers":["Acme"],"engines":{"shield":"*"},
            "capabilities":["structured-rules-v1","argument-rules-v1","settings-v1"],
            "settings":{
                "tools":{"type":"list","description":"Build tools","items":{"type":"string"},"max_items":4},
                "target":{"type":"string","description":"Make target",
                    "setup":{"ask_when":[{"setting":"tools","contains":"make"}]}}},
            "rules":[{"id":"tools","decision":"allow",
                "conditions":{"domain":"argv","executable":{"setting":"tools"},"arguments":{"kind":"any"}}}]})
        .to_string();
        let (name, declaration) = {
            let flow = Flow::new(&pack, BTreeMap::new(), Walk::All).unwrap();
            flow.declarations
                .into_iter()
                .find(|(name, _)| name == "target")
                .unwrap()
        };
        for saved in [json!("make"), json!(["make"])] {
            let flow = Flow::new(
                &pack,
                BTreeMap::from([("tools".into(), saved.clone())]),
                Walk::All,
            )
            .unwrap();
            assert!(flow.asks(&name, &declaration, &Answers::new()), "{saved}");
        }
        let flow = Flow::new(
            &pack,
            BTreeMap::from([("tools".into(), json!("cargo"))]),
            Walk::All,
        )
        .unwrap();
        assert!(!flow.asks(&name, &declaration, &Answers::new()));
    }
}
