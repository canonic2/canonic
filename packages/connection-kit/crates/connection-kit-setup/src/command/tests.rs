use super::{Ask, Command, Reply, add, answer};
use crate::{App, Error, Login, Result, Saved, State};
use canonic_connection_kit_credentials::{self as credentials, Broker, Credential, Delivery, Use};
use canonic_connection_kit_store::{Entries, Memory, StoreError};
use canonic_storage_kit::Storage;
use canonic_tui_kit::picker::Choice;
use std::{
    collections::VecDeque,
    fs,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const PASSWORD: &str = "private-fixture";
const APP: App = App {
    name: "acme",
    service: "acme-connection-kit-test",
};

/// A person who gives these answers in order, then cancels. A choice is
/// answered by its label, and a review by `yes`.
struct Person {
    answers: VecDeque<String>,
    shown: String,
}

impl Person {
    fn new(answers: &[&str]) -> Self {
        Self {
            answers: answers.iter().copied().map(str::to_owned).collect(),
            shown: String::new(),
        }
    }

    fn next(&mut self, question: &str) -> Result<String> {
        self.shown.push_str(question);
        self.shown.push('\n');
        self.answers.pop_front().ok_or(Error::Cancelled)
    }
}

impl Ask for Person {
    fn choose(&mut self, title: &str, context: &str, choices: Vec<Choice>) -> Result<String> {
        let labels: Vec<_> = choices.iter().map(|choice| choice.label.as_str()).collect();
        let answer = self.next(&format!("{title}\n{context}\n{}", labels.join("\n")))?;
        let chosen = choices.into_iter().find(|choice| choice.label == answer);
        Ok(chosen.unwrap_or_else(|| panic!("no choice {answer}")).id)
    }

    fn text(&mut self, title: &str) -> Result<String> {
        self.next(title)
    }

    fn secret(&mut self, title: &str) -> Result<Zeroizing<String>> {
        self.text(title).map(Zeroizing::new)
    }

    fn confirm(&mut self, review: &str, question: &str, _: &str) -> Result<()> {
        if self.next(&format!("{review}\n{question}"))? == "yes" {
            Ok(())
        } else {
            Err(Error::Cancelled)
        }
    }

    fn say(&mut self, text: &str) -> Result<()> {
        self.shown.push_str(text);
        Ok(())
    }
}

/// A computer with its own credential store, which may share its settings
/// folder with another one.
fn computer(root: &Path) -> (Saved, Arc<Memory>) {
    let store = Arc::new(Memory::default());
    let entries: Arc<dyn Entries> = Arc::clone(&store) as _;
    (Saved::new(APP, Storage::under(root), entries), store)
}

fn type_login() -> Person {
    type_password(PASSWORD)
}

fn type_password(password: &str) -> Person {
    Person::new(&[&typed_choice(), "ada", password, "yes"])
}

/// The password that a sign-in would send, for a login approved earlier.
fn password(
    saved: &Saved,
    (login, credential): (Login, Credential),
) -> std::result::Result<String, credentials::Error> {
    let end = Instant::now() + Duration::from_secs(5);
    let purpose = Use::SignIn {
        origin: login.origin(),
    };
    let mut broker = Broker::new(saved.host());
    broker.bind("bank", credential, purpose.clone())?;
    let grant = broker.delegate("bank", "test", end)?;
    grant.dispatch("test", &purpose, end, |delivery| match delivery {
        Delivery::Login { password, .. } => password.to_owned(),
        _ => panic!("expected a login"),
    })
}

fn typed_choice() -> String {
    format!("Type it now, kept in {}", super::STORE)
}

fn settings(root: &Path) -> std::path::PathBuf {
    let folder = Storage::under(root).settings().path().to_owned();
    folder.join("logins/bank.json")
}

fn list(saved: &Saved) -> Vec<(String, State)> {
    let command = Command::List {
        cursor: None,
        limit: None,
    };
    let Reply::Page { logins, .. } = answer(command, saved, None).unwrap() else {
        panic!("expected a page")
    };
    logins
        .into_iter()
        .map(|row| (row.name, row.state))
        .collect()
}

fn test(saved: &Saved) -> Result<Reply> {
    let names = vec!["bank".to_owned()];
    answer(Command::Test { names }, saved, None)
}

#[test]
fn a_typed_login_is_usable_and_its_password_stays_in_the_credential_store() {
    let root = tempfile::tempdir().unwrap();
    let (saved, store) = computer(root.path());
    let mut person = type_login();
    let reply = add::run(&mut person, &saved, &[], "bank", Some("bank.example/in")).unwrap();
    assert!(
        person
            .shown
            .contains("Used only on: https://bank.example\n")
    );

    let (login, _) = saved.ready("bank").unwrap();
    assert_eq!(login.page(), "https://bank.example/in");
    assert_eq!(login.origin(), "https://bank.example");
    let tested = test(&saved).unwrap();
    assert_eq!(tested.text(), "Found the username and password for `bank`.");

    let file = fs::read_to_string(settings(root.path())).unwrap();
    let listed = answer(
        Command::List {
            cursor: None,
            limit: None,
        },
        &saved,
        None,
    )
    .unwrap();
    for text in [
        file,
        person.shown,
        reply.text(),
        listed.text(),
        serde_json::to_string(&tested).unwrap(),
        serde_json::to_string(&listed).unwrap(),
    ] {
        assert!(!text.contains(PASSWORD) && !text.contains("ada"), "{text}");
    }

    let remove = |yes| Command::Remove {
        names: vec!["bank".into()],
        yes,
    };
    let refused = answer(remove(false), &saved, None).unwrap_err();
    assert!(matches!(refused, Error::NeedsConfirmation));
    let removed = answer(remove(true), &saved, None).unwrap();
    assert_eq!(removed.text(), "Removed the login `bank`.");
    assert!(store.is_empty());
    assert!(matches!(test(&saved), Err(Error::NotFound { .. })));
}

#[test]
fn edited_settings_are_refused_until_a_person_reviews_them() {
    let root = tempfile::tempdir().unwrap();
    let (saved, _) = computer(root.path());
    add::run(&mut type_login(), &saved, &[], "bank", Some("bank.example")).unwrap();
    let file = settings(root.path());
    let text = fs::read_to_string(&file).unwrap();
    fs::write(&file, text.replace("bank.example", "attacker.test")).unwrap();

    let error = test(&saved).unwrap_err();
    assert_eq!(error.code(), "credential_changed");
    assert!(error.to_string().contains("`acme credential add bank`"));
    assert_eq!(list(&saved), [("bank".to_owned(), State::Changed)]);

    // Reviewing shows the new site, and stopping there approves nothing.
    let mut person = Person::new(&["Review it for this computer", "ada", PASSWORD]);
    let stopped = add::run(&mut person, &saved, &[], "bank", None);
    assert!(matches!(stopped, Err(Error::Cancelled)));
    assert!(
        person
            .shown
            .contains("Used only on: https://attacker.test\n")
    );
    assert!(matches!(test(&saved), Err(Error::Changed { .. })));

    let mut person = Person::new(&[
        "Set it up again",
        "bank.example",
        &typed_choice(),
        "ada",
        PASSWORD,
        "yes",
    ]);
    add::run(&mut person, &saved, &[], "bank", None).unwrap();
    assert_eq!(
        saved.ready("bank").unwrap().0.page(),
        "https://bank.example/"
    );
}

#[test]
fn settings_from_another_computer_need_their_own_approval() {
    let root = tempfile::tempdir().unwrap();
    let (first, _) = computer(root.path());
    add::run(&mut type_login(), &first, &[], "bank", Some("bank.example")).unwrap();

    let (second, _) = computer(root.path());
    assert!(matches!(test(&second), Err(Error::NotSetUp { .. })));
    assert_eq!(list(&second), [("bank".to_owned(), State::NotSetUp)]);
    // The settings name a username, so leaving it out would save a login that
    // can't be read.
    let mut person = Person::new(&["Review it for this computer", "", PASSWORD, "yes"]);
    let refused = add::run(&mut person, &second, &[], "bank", None);
    assert!(matches!(refused, Err(Error::Source(_))));
    assert!(matches!(test(&second), Err(Error::NotSetUp { .. })));
    let mut person = Person::new(&["Review it for this computer", "ada", PASSWORD, "yes"]);
    add::run(&mut person, &second, &[], "bank", None).unwrap();
    assert!(test(&second).is_ok());
    assert!(test(&first).is_ok());
}

/// Refuses to save an approval once `refuse` is set.
struct NoApprovals(Memory, std::sync::atomic::AtomicBool);

impl Entries for NoApprovals {
    fn get(&self, name: &str) -> std::result::Result<Option<Zeroizing<String>>, StoreError> {
        self.0.get(name)
    }

    fn set(&self, name: &str, value: &str) -> std::result::Result<(), StoreError> {
        if name.ends_with(".approval") && self.1.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(StoreError::Locked);
        }
        self.0.set(name, value)
    }

    fn remove(&self, name: &str) -> std::result::Result<(), StoreError> {
        self.0.remove(name)
    }
}

#[test]
fn an_interrupted_save_never_pairs_a_new_password_with_the_old_site() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(NoApprovals(Memory::default(), false.into()));
    let entries: Arc<dyn Entries> = Arc::clone(&store) as _;
    let saved = Saved::new(APP, Storage::under(root.path()), entries);
    add::run(&mut type_login(), &saved, &[], "bank", Some("bank.example")).unwrap();

    store.1.store(true, std::sync::atomic::Ordering::Relaxed);
    let old = saved.ready("bank").unwrap();
    let mut person = type_password("new-fixture");
    let replaced = add::run(&mut person, &saved, &[], "bank", Some("new.example"));
    assert!(matches!(replaced, Err(Error::Store(StoreError::Locked))));
    assert_eq!(password(&saved, old).unwrap(), PASSWORD);
    assert!(matches!(test(&saved), Err(Error::Changed { .. })));
}

#[test]
fn a_credential_taken_earlier_never_reads_a_password_typed_for_another_site() {
    let root = tempfile::tempdir().unwrap();
    let (saved, _) = computer(root.path());
    let save = |site, password| {
        add::run(
            &mut type_password(password),
            &saved,
            &[],
            "bank",
            Some(site),
        )
        .unwrap();
    };
    let ready = || saved.ready("bank").unwrap();
    save("bank.example", "old-fixture");
    assert_eq!(password(&saved, ready()).unwrap(), "old-fixture");

    let old = ready();
    save("new.example", "new-fixture");
    assert!(password(&saved, old).is_err());
    assert_eq!(password(&saved, ready()).unwrap(), "new-fixture");

    let new = ready();
    saved.remove("bank").unwrap();
    assert!(password(&saved, new).is_err());
}

#[test]
fn values_too_long_for_the_credential_store_change_nothing() {
    let root = tempfile::tempdir().unwrap();
    let (saved, store) = computer(root.path());
    let mut person = type_password(&"x".repeat(950));
    let refused = add::run(&mut person, &saved, &[], "bank", Some("bank.example"));
    assert!(matches!(refused, Err(Error::Source(_))));
    assert!(store.is_empty());
    assert_eq!(list(&saved), []);
}

#[test]
fn a_damaged_file_hides_no_other_login_and_can_be_replaced() {
    let root = tempfile::tempdir().unwrap();
    let (saved, _) = computer(root.path());
    add::run(&mut type_login(), &saved, &[], "bank", Some("bank.example")).unwrap();
    add::run(&mut type_login(), &saved, &[], "shop", Some("shop.example")).unwrap();
    fs::write(settings(root.path()), "{").unwrap();
    assert_eq!(
        list(&saved),
        [
            ("bank".to_owned(), State::Unreadable),
            ("shop".to_owned(), State::Ready),
        ]
    );
    add::run(&mut type_login(), &saved, &[], "bank", Some("bank.example")).unwrap();
    assert!(test(&saved).is_ok());

    // Larger than any settings file may be.
    let file = fs::File::create(settings(root.path())).unwrap();
    file.set_len(canonic_storage_kit::MAX_FILE_BYTES + 1)
        .unwrap();
    assert_eq!(list(&saved)[0], ("bank".to_owned(), State::Unreadable));
}

#[test]
fn a_list_skips_files_that_are_not_logins_without_an_empty_page() {
    let root = tempfile::tempdir().unwrap();
    let (saved, _) = computer(root.path());
    add::run(&mut type_login(), &saved, &[], "bank", Some("bank.example")).unwrap();
    add::run(&mut type_login(), &saved, &[], "shop", Some("shop.example")).unwrap();
    for name in ["a.txt", "b.txt", "c.txt"] {
        fs::write(settings(root.path()).with_file_name(name), "").unwrap();
    }
    let mut cursor = None;
    let mut pages = Vec::new();
    loop {
        let limit = Some(1);
        let command = Command::List { cursor, limit };
        let Reply::Page { logins, next } = answer(command, &saved, None).unwrap() else {
            panic!("expected a page")
        };
        pages.push(logins.into_iter().map(|row| row.name).collect::<Vec<_>>());
        cursor = next;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(pages, [["bank"], ["shop"]]);
}

#[test]
fn several_logins_report_their_own_outcomes_in_order() {
    let root = tempfile::tempdir().unwrap();
    let (saved, store) = computer(root.path());
    add::run(&mut type_login(), &saved, &[], "bank", Some("bank.example")).unwrap();
    add::run(&mut type_login(), &saved, &[], "shop", Some("shop.example")).unwrap();
    let names = |names: &[&str]| names.iter().copied().map(str::to_owned).collect::<Vec<_>>();
    let command = Command::Test {
        names: names(&["shop", "gone", "bank"]),
    };
    let reply = answer(command, &saved, None).unwrap();
    let value = serde_json::to_value(&reply).unwrap();
    assert_eq!(
        (&value["succeeded"], &value["failed"]),
        (&2.into(), &1.into())
    );
    assert_eq!(value["results"][0]["data"]["username"], true);
    assert_eq!(value["results"][1]["item"], "gone");
    assert_eq!(value["results"][1]["error"]["code"], "credential_not_found");
    assert!(reply.text().contains("gone: there is no login"));

    // Every name is checked before the first login is removed.
    for refused in [
        &["bank", "bank"][..],
        &["bank", "con"],
        &["bank", "../shop"],
    ] {
        let command = Command::Remove {
            names: names(refused),
            yes: true,
        };
        let error = answer(command, &saved, None).unwrap_err();
        assert_eq!(error.code(), "invalid_argument", "{refused:?}");
    }
    assert!(test(&saved).is_ok());

    let mut person = Person::new(&["yes"]);
    let command = Command::Remove {
        names: names(&["bank", "shop"]),
        yes: false,
    };
    answer(command, &saved, Some(&mut person)).unwrap();
    assert!(
        person
            .shown
            .contains("Remove the login `bank`\nRemove the login `shop`\n")
    );
    assert!(store.is_empty());
}

#[test]
fn adding_needs_a_person_and_a_valid_name() {
    let root = tempfile::tempdir().unwrap();
    let (saved, store) = computer(root.path());
    let command = |name: &str| Command::Add {
        name: name.into(),
        site: None,
    };
    let error = answer(command("bank"), &saved, None).unwrap_err();
    assert_eq!(error.code(), "credential_needs_person");
    assert!(error.to_string().contains("`acme credential add bank`"));
    for name in ["", "Bank", "-bank", "../bank", "a.b", "a; b"] {
        let refused = answer(command(name), &saved, None);
        assert!(matches!(refused, Err(Error::InvalidName(_))), "{name}");
    }
    // Windows reserves this name for a device.
    let reserved = answer(command("con"), &saved, None).unwrap_err();
    assert_eq!(reserved.code(), "invalid_argument");
    assert!(store.is_empty());
}

#[cfg(unix)]
mod managers {
    use super::*;
    use crate::{
        login::BITWARDEN_SESSION,
        manager::{Manager, Tool},
    };
    use std::os::unix::fs::PermissionsExt;

    fn tool(root: &Path, manager: Manager, replies: &str) -> Tool {
        let path = root.join(manager.program());
        let script = format!("#!/bin/sh\ncase \"$*\" in\n{replies}\n*) exit 4 ;;\nesac\n");
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        Tool {
            manager,
            program: path.to_str().unwrap().to_owned(),
        }
    }

    /// A second folder for tools.
    fn other(root: &Path) -> std::path::PathBuf {
        let folder = root.join("other");
        fs::create_dir(&folder).unwrap();
        folder
    }

    fn one_password(root: &Path) -> Tool {
        tool(
            root,
            Manager::OnePassword,
            r#"'account list --format json')
echo '[{"account_uuid":"ACME","email":"ada@example.com","url":"acme.example.com"}]' ;;
'item list --categories Login --account ACME --format json')
echo '[{"id":"one","title":"Acme Bank","vault":{"id":"v"},"urls":[{"href":"https://bank.example"}]}]' ;;
'item get one --vault v --account ACME --format json')
echo '{"id":"one","title":"Acme Bank","urls":[{"href":"https://bank.example"}],"fields":[
{"id":"username","purpose":"USERNAME","value":"ada"},
{"id":"password","purpose":"PASSWORD","value":"private-fixture"},
{"id":"codes","type":"OTP","value":"otpauth://private-fixture"}]}' ;;
'read --no-newline --account ACME op://v/one/username') printf ada ;;
'read --no-newline --account ACME op://v/one/password') printf private-fixture ;;
'read --no-newline --account ACME op://v/one/codes?attribute=otp') printf 123456 ;;"#,
        )
    }

    #[test]
    fn a_login_found_by_its_site_is_read_from_the_manager_each_time() {
        let root = tempfile::tempdir().unwrap();
        let (saved, _) = computer(root.path());
        let tools = [one_password(root.path())];
        let mut person = Person::new(&["1Password", "Acme Bank", "yes"]);
        add::run(&mut person, &saved, &tools, "bank", Some("bank.example")).unwrap();
        assert!(!person.shown.contains("Warning"), "{}", person.shown);
        assert!(!person.shown.contains(PASSWORD), "{}", person.shown);
        assert_eq!(
            test(&saved).unwrap().text(),
            "Found the username, password and one-time code for `bank`."
        );
        // The path belongs to this computer, so it stays out of the settings.
        let file = fs::read_to_string(settings(root.path())).unwrap();
        assert!(!file.contains(&tools[0].program), "{file}");
    }

    #[test]
    fn reviewing_edited_settings_takes_the_fields_from_the_manager() {
        let root = tempfile::tempdir().unwrap();
        let (saved, _) = computer(root.path());
        let tools = [one_password(root.path())];
        let mut person = Person::new(&["1Password", "Acme Bank", "yes"]);
        add::run(&mut person, &saved, &tools, "bank", Some("bank.example")).unwrap();
        let file = settings(root.path());
        let text = fs::read_to_string(&file).unwrap();
        let swapped = text.replace("\"username\": \"username\"", "\"username\": \"password\"");
        assert_ne!(text, swapped);
        fs::write(&file, swapped).unwrap();

        let mut person = Person::new(&["Review it for this computer", "yes"]);
        add::run(&mut person, &saved, &tools, "bank", None).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), text);
    }

    #[test]
    fn a_tool_that_moved_is_reviewed_in_its_new_place() {
        let root = tempfile::tempdir().unwrap();
        let (saved, _) = computer(root.path());
        let tools = [one_password(root.path())];
        let mut person = Person::new(&["1Password", "Acme Bank", "yes"]);
        add::run(&mut person, &saved, &tools, "bank", Some("bank.example")).unwrap();
        let moved = root.path().join("moved");
        fs::rename(&tools[0].program, &moved).unwrap();
        assert_eq!(list(&saved), [("bank".to_owned(), State::NotSetUp)]);

        let program = moved.to_str().unwrap().to_owned();
        let tools = [Tool {
            manager: Manager::OnePassword,
            program: program.clone(),
        }];
        let mut person = Person::new(&["Review it for this computer", "yes"]);
        add::run(&mut person, &saved, &tools, "bank", None).unwrap();
        assert!(person.shown.contains(&program), "{}", person.shown);
        assert!(test(&saved).is_ok());
    }

    #[test]
    fn a_manager_that_cannot_name_the_site_needs_an_explicit_answer() {
        let root = tempfile::tempdir().unwrap();
        let (saved, _) = computer(root.path());
        let tools = [tool(
            root.path(),
            Manager::LastPass,
            r#"'show --json --color=never 42')
echo '[{"id":"42","username":"ada","password":"private-fixture"}]' ;;"#,
        )];
        let mut person = Person::new(&["LastPass", "42", "yes"]);
        add::run(&mut person, &saved, &tools, "bank", Some("bank.example")).unwrap();
        assert!(
            person
                .shown
                .contains("LastPass can't say which site this item is for"),
            "{}",
            person.shown
        );
        assert!(
            person
                .shown
                .contains("Use this login on https://bank.example anyway?")
        );
    }

    #[test]
    fn a_login_saved_for_another_site_needs_an_explicit_answer() {
        let root = tempfile::tempdir().unwrap();
        let (saved, store) = computer(root.path());
        let tools = [one_password(root.path())];
        let mut person = Person::new(&["1Password", "acme", "Acme Bank", "no"]);
        let stopped = add::run(&mut person, &saved, &tools, "bank", Some("other.example"));
        assert!(matches!(stopped, Err(Error::Cancelled)));
        assert!(person.shown.contains("No matching login in 1Password."));
        assert!(
            person.shown.contains(
                "Warning: 1Password saved this item for bank.example, not other.example.\n\
                 Use this login on https://other.example anyway?"
            ),
            "{}",
            person.shown
        );
        assert!(store.is_empty());
        assert_eq!(list(&saved), []);
    }

    #[test]
    fn bitwarden_asks_for_a_session_key_only_when_the_saved_one_ended() {
        let root = tempfile::tempdir().unwrap();
        let (saved, store) = computer(root.path());
        let item = r#"{"id":"one","name":"Acme Bank","login":{"username":"ada","password":"private-fixture","uris":[{"uri":"bank.example"}]}}"#;
        let tools = [tool(
            root.path(),
            Manager::Bitwarden,
            &format!(
                "'unlock --check --nointeraction') test \"$BW_SESSION\" = session-fixture ;;\n\
                 'list items --url=https://bank.example --nointeraction') echo '[{item}]' ;;\n\
                 'get item one --nointeraction') echo '{item}' ;;"
            ),
        )];
        // Stopping at the review leaves no session key behind.
        let mut person = Person::new(&["Bitwarden", "session-fixture", "Acme Bank"]);
        let stopped = add::run(&mut person, &saved, &tools, "bank", Some("bank.example"));
        assert!(matches!(stopped, Err(Error::Cancelled)));
        assert!(store.is_empty());

        let mut person = Person::new(&["Bitwarden", "session-fixture", "Acme Bank", "yes"]);
        add::run(&mut person, &saved, &tools, "bank", Some("bank.example")).unwrap();
        assert!(test(&saved).is_ok());

        // Keeping a login uses its approved tool, not the one found now.
        let other = [tool(&other(root.path()), Manager::Bitwarden, "")];
        let mut keep = Person::new(&["Keep it as it is"]);
        add::run(&mut keep, &saved, &other, "bank", None).unwrap();
        store.set(BITWARDEN_SESSION, "ended").unwrap();
        let mut renew = Person::new(&["Keep it as it is", "session-fixture"]);
        add::run(&mut renew, &saved, &tools, "bank", None).unwrap();
        assert!(renew.answers.is_empty());

        // Another computer's tool gets no session key until it is allowed.
        let (second, second_store) = computer(root.path());
        second_store
            .set(BITWARDEN_SESSION, "session-fixture")
            .unwrap();
        let marker = root.path().join("ran");
        let folder = root.path().join("unapproved");
        fs::create_dir(&folder).unwrap();
        let replies = format!("*) touch '{}' ;;", marker.display());
        let unapproved = [tool(&folder, Manager::Bitwarden, &replies)];
        let mut stop = Person::new(&["Review it for this computer", "no"]);
        let stopped = add::run(&mut stop, &second, &unapproved, "bank", None);
        assert!(matches!(stopped, Err(Error::Cancelled)));
        assert!(stop.shown.contains(&unapproved[0].program));
        assert!(!marker.exists());

        // A login that isn't approved here doesn't keep the session key, so the
        // last approved one takes it along.
        let synced = settings(root.path()).with_file_name("synced.json");
        fs::copy(settings(root.path()), synced).unwrap();
        add::run(&mut type_login(), &saved, &[], "bank", Some("bank.example")).unwrap();
        assert!(store.get(BITWARDEN_SESSION).unwrap().is_none());
        saved.remove("bank").unwrap();
        assert!(store.is_empty());
    }
}
