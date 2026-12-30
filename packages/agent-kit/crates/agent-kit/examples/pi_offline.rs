//! Verify private RPC history and independent forks against a trusted local Pi CLI.
use canonic_agent_kit::{
    dispatch::{
        Draft,
        context::input::{Commands, Prepared, Standalone},
        history,
        workspace::menu::{Collision, Item, items},
    },
    pi::{
        Answer, Client, Event, Progress,
        history::{Log, checkpoints::Keep},
        line,
        sessions::{Action, Choice, Identity, Outcome, Rollback, Transition, choices, copy},
    },
    sessions::{Exchange, InputMode, Limits},
};
use serde_json::{Value, json};
use std::{
    env,
    error::Error,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn main() -> Result<()> {
    let mut args = env::args_os().skip(1).map(PathBuf::from);
    let node = args.next().ok_or("supply an absolute Node path")?;
    let cli = args.next().ok_or("supply an absolute Pi CLI path")?;
    if !node.is_absolute() || !cli.is_absolute() || args.next().is_some() {
        return Err("expected only absolute Node and Pi paths".into());
    }
    let temp = tempfile::Builder::new().prefix("pi-offline-").tempdir()?;
    let peer = Peer {
        node,
        cli,
        home: temp.path().canonicalize()?,
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(peer.verify())
}

fn limits() -> Limits {
    Limits {
        timeout: Some(Duration::from_secs(30)),
        ..Limits::default()
    }
}

fn seed(cwd: &Path) -> String {
    let ts = "2026-01-01T00:00:00.000Z";
    let id = "4567bc83-bde1-4b1a-ab9c-684e65112d2f";
    let entries = [
        json!({"type":"session","version":3,"id":id,"timestamp":ts,"cwd":cwd}),
        json!({"type":"thinking_level_change","id":"00000000","parentId":null,
            "timestamp":ts,"thinkingLevel":"off"}),
        json!({"type":"message","id":"11111111","parentId":"00000000","timestamp":ts,
            "message":{"role":"user","timestamp":1_767_225_600_000_u64,"content":"one"}}),
        json!({"type":"message","id":"22222222","parentId":"11111111","timestamp":ts,
            "message":{"role":"assistant","timestamp":1_767_225_600_000_u64,"content":[{"type":"text","text":"two"}],
            "provider":"example","model":"example","api":"example","stopReason":"stop",
            "usage":{"input":1,"output":1,"cacheRead":0,"cacheWrite":0,"totalTokens":2,
            "cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0}}}}),
        json!({"type":"message","id":"33333333","parentId":"22222222","timestamp":ts,
            "message":{"role":"user","timestamp":1_767_225_600_000_u64,"content":[{"type":"text","text":"three"}]}}),
    ];
    let mut out = String::new();
    for row in entries {
        out.push_str(&row.to_string());
        out.push('\n');
    }
    out
}

struct Peer {
    node: PathBuf,
    cli: PathBuf,
    home: PathBuf,
}

impl Peer {
    fn command(&self, cwd: &Path) -> Command {
        let mut cmd = Command::new(&self.node);
        cmd.current_dir(cwd)
            .env_clear()
            .env("HOME", &self.home)
            .env("PI_CODING_AGENT_DIR", self.home.join("profile"))
            .env("PI_OFFLINE", "1")
            .arg(&self.cli)
            .args([
                "--offline",
                "--no-approve",
                "--no-mcp",
                "--no-skills",
                "--no-prompt-templates",
                "--no-themes",
                "--no-context-files",
            ]);
        cmd
    }

    async fn open(&self, cwd: &Path, file: &Path) -> Result<Session> {
        Self::attach(self.command(cwd), file).await
    }

    async fn attach(mut cmd: Command, file: &Path) -> Result<Session> {
        cmd.args(["--no-extensions", "--no-tools", "--session"])
            .arg(file);
        let (mut client, process) = Client::spawn(cmd)?;
        let first = client.command("get_state", json!({}))?;
        let mut pipe = process.exchange(line(&first)?, InputMode::Interactive, limits())?;
        let state = response(&mut client, &mut pipe).await?;
        let identity = Identity::read(&state)?;
        if identity.file.as_deref().map(Path::new) != Some(file) {
            return Err("unexpected session file".into());
        }
        let log = Log::new(&client, &identity.session, history::Limits::default())?;
        Ok(Session {
            client,
            pipe,
            identity,
            log,
        })
    }

    async fn verify(&self) -> Result<()> {
        let cwd = self.home.join("source");
        let target = self.home.join("destination");
        fs::create_dir(&cwd)?;
        fs::create_dir(&target)?;
        let file = self.home.join("source session.jsonl");
        let original = seed(&cwd);
        fs::write(&file, &original)?;
        let mut source = self.open(&cwd, &file).await?;
        let full = ["one", "two", "three"];
        source.check(&full).await?;
        let boundary = source.last().await?;
        println!("Verified native session, active branch and user entry");
        for (name, choice, expected) in [
            ("snapshot", None, &full[..]),
            ("branch", Some(boundary), &full[..2]),
        ] {
            let branch = source
                .log
                .branch(|ts| (ts == "2026-01-01T00:00:00.000Z").then_some(1_767_225_600_000))?;
            let cut = if name == "branch" {
                branch.retained("11111111", Some(1_767_225_600_000))?
            } else {
                branch.select(Keep::All, &[])?
            };
            let selected = cut.choice(choice.as_slice())?;
            if fs::read_to_string(&file)? != original {
                return Err("source changed before copying".into());
            }
            let directory = self.home.join(name);
            fs::create_dir(&directory)?;
            let outcome = copy::create(
                self.command(&target),
                &source.identity,
                &directory,
                selected,
                copy::Preset::Minimal,
                limits(),
            )
            .await?;
            let Outcome::Changed { identity, draft } = outcome else {
                return Err("unexpected cancellation".into());
            };
            let text = draft.as_ref().map(|item| item.text.as_str());
            if text != (name == "branch").then_some("three") {
                return Err("unexpected fork draft".into());
            }
            let path = Path::new(identity.file.as_deref().ok_or("unsaved fork")?);
            let mut reopened = self.open(&target, path).await?;
            if reopened.identity != identity {
                return Err("reopened the wrong conversation".into());
            }
            reopened.check(expected).await?;
            if !cut.matches(&reopened.log.branch(|_| None)?) {
                return Err("unexpected native entry sequence".into());
            }
            drop(reopened.pipe.finish().await?);
            source.check(&full).await?;
            if fs::read_to_string(&file)? != original {
                return Err("source was modified".into());
            }
            println!("Verified reopened {name} and unchanged active source");
        }
        self.rollback(&mut source, &cwd, &full).await?;
        if fs::read_to_string(&file)? != original {
            return Err("source changed during rollback".into());
        }
        drop(source.pipe.finish().await?);
        self.decline(&cwd, &file, &full).await?;
        if fs::read_to_string(&file)? != original {
            return Err("source changed after cancellation".into());
        }
        Ok(())
    }

    async fn decline(&self, cwd: &Path, file: &Path, full: &[&str]) -> Result<()> {
        let extension = self.home.join("decline.mjs");
        fs::write(&extension, include_str!("pi_offline/decline.mjs"))?;
        let template = self.home.join("menu-check.md");
        fs::write(&template, "Template loaded for the menu test.")?;
        let mut cmd = self.command(cwd);
        cmd.arg("--extension")
            .arg(extension)
            .arg("--prompt-template")
            .arg(template);
        let mut session = Self::attach(cmd, file).await?;
        session.check(full).await?;
        session.handoff(&self.home).await?;
        session.decline().await?;
        session.check(full).await?;
        drop(session.pipe.finish().await?);
        println!("Verified extension dialog, refused fork and unchanged active branch");
        Ok(())
    }

    async fn rollback(&self, source: &mut Session, cwd: &Path, full: &[&str]) -> Result<()> {
        let original = source.identity.clone();
        source.rollback(&self.home).await?;
        source.check(&full[..2]).await?;
        let path = Path::new(
            source
                .identity
                .file
                .as_deref()
                .ok_or("missing rewound file")?,
        );
        let mut reopened = self.open(cwd, path).await?;
        if reopened.identity != source.identity {
            return Err("reopened a different fork".into());
        }
        reopened.check(&full[..2]).await?;
        drop(reopened.pipe.finish().await?);
        source.change(Action::Resume(original.clone())).await?;
        if source.identity != original {
            return Err("incorrect source after resume".into());
        }
        source.check(full).await?;
        println!("Verified live rollback, reopened branch and resumed original");
        let leaf = source.log.leaf().ok_or("missing active branch")?.to_owned();
        source.change(Action::Clone { leaf }).await?;
        source.check(full).await?;
        source.change(Action::Fresh).await?;
        source.refresh().await?;
        if !matches!(source.log.transcript(), Err(history::Error::Empty)) {
            return Err("fresh session did not return an empty history".into());
        }
        println!("Verified native clone and empty new session");
        Ok(())
    }
}

struct Session {
    client: Client,
    pipe: Exchange,
    identity: Identity,
    log: Log,
}

async fn response(client: &mut Client, pipe: &mut Exchange) -> Result<Value> {
    loop {
        match client.receive(pipe.next_record().await?)? {
            Event::Notification(_) => {}
            Event::Response(mut reply) if reply["success"] == true => {
                return Ok(reply["data"].take());
            }
            _ => return Err("unexpected Pi control response".into()),
        }
    }
}

async fn drive(
    pipe: &mut Exchange,
    first: &Value,
    mut receive: impl FnMut(Value) -> canonic_agent_kit::relay::Result<Progress>,
) -> Result<()> {
    pipe.send(&line(first)?).await?;
    loop {
        match receive(pipe.next_record().await?)? {
            Progress::Send(next) => pipe.send(&line(&next)?).await?,
            Progress::Other(Event::Notification(_)) => {}
            Progress::Other(_) => return Err("unexpected session activity".into()),
            Progress::Ready => return Ok(()),
        }
    }
}

fn check_menu(data: &Value) -> Result<()> {
    let rows = data["commands"]
        .as_array()
        .ok_or("expected native commands")?;
    let names = rows
        .iter()
        .map(|row| row["name"].as_str().ok_or("expected command name"))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let sources = rows
        .iter()
        .filter(|row| row["name"] == "menu-check")
        .map(|row| row["source"].as_str())
        .collect::<Vec<_>>();
    let visible = items(names.iter().copied(), [], true, Collision::Native);
    let selected = visible
        .iter()
        .filter_map(|item| match *item {
            Item::Command(i) if names[i] == "menu-check" => rows[i]["source"].as_str(),
            _ => None,
        })
        .collect::<Vec<_>>();
    if sources != [Some("extension"), Some("prompt")] || selected != ["extension"] {
        return Err("unexpected Pi command precedence".into());
    }
    Ok(())
}

impl Session {
    async fn handoff(&mut self, home: &Path) -> Result<()> {
        let request = self.client.command("get_commands", json!({}))?;
        self.pipe.send(&line(&request)?).await?;
        let data = response(&mut self.client, &mut self.pipe).await?;
        let live = Commands::pi(&data)?;
        check_menu(&data)?;
        let cached = Commands::new(["git/hello", "menu-check"])?;
        let history = "🚲 $deploy\n";
        let mut pending = Some(history);
        for (text, bare) in [
            ("/git/hello WORLD", true),
            ("/menu-check selected", true),
            ("🧪 $review", false),
            ("next", false),
        ] {
            let draft = Draft {
                text: text.to_owned(),
                attachments: Vec::new(),
            };
            let prompt = Prepared::draft(
                pending,
                &draft,
                Some(Standalone {
                    cached: &cached,
                    live: &live,
                }),
                |own| Ok(own.to_owned()),
            )?;
            if prompt.is_command() != bare {
                return Err("Pi grouped command was not recognized".into());
            }
            let records = self
                .client
                .inline_prompt(&prompt, &[], &live, "agent-kit-context")?;
            for record in &records {
                self.pipe.send(&line(record)?).await?;
            }
            for _ in records {
                let result = response(&mut self.client, &mut self.pipe).await?;
                if result["disposition"] != "handled" {
                    return Err("unexpected Pi input disposition".into());
                }
            }
            if !prompt.deferred() {
                pending = None;
            }
        }
        let observed = fs::read_to_string(home.join("observed.jsonl"))?;
        let rows = observed
            .lines()
            .map(serde_json::from_str::<Value>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if rows
            != [
                json!({"command":"WORLD"}),
                json!({"menu":"selected"}),
                json!({"valid":true,"history":history,"input":"🧪 $review"}),
                json!({"valid":true,"history":"","input":"next"}),
            ]
        {
            return Err("Pi extension saw the wrong command or history boundary".into());
        }
        println!(
            "Verified command precedence, grouped command and one-shot Unicode history handoff"
        );
        Ok(())
    }

    async fn decline(&mut self) -> Result<()> {
        let menu = [self.last().await?];
        let branch = self.log.branch(|_| Some(1_767_225_600_000))?;
        let cut = branch.retained("11111111", Some(1_767_225_600_000))?;
        let (mut op, first) =
            Rollback::begin(&mut self.client, &cut, &menu, history::Limits::default())?;
        let mut declined = false;
        drive(&mut self.pipe, &first, |frame| {
            let event = op.receive(frame)?;
            if let Progress::Other(Event::Question { key, ref request }) = event
                && request["method"] == "confirm"
                && request["title"] == "Fork this test session?"
                && !declined
            {
                let response = op.answer(key, Answer::Confirm(false))?;
                declined = true;
                return Ok(Progress::Send(response));
            }
            Ok(event)
        })
        .await?;
        let (outcome, log) = op.finish(|old, new| old == new && old == &self.identity)?;
        if !declined || !matches!(outcome, Outcome::Cancelled) || self.log.leaf() != log.leaf() {
            return Err("extension did not cancel the reviewed fork".into());
        }
        self.log = log;
        Ok(())
    }

    async fn rollback(&mut self, home: &Path) -> Result<()> {
        let menu = [self.last().await?];
        let branch = self.log.branch(|_| Some(1_767_225_600_000))?;
        let cut = branch.retained("11111111", Some(1_767_225_600_000))?;
        let (mut op, first) =
            Rollback::begin(&mut self.client, &cut, &menu, history::Limits::default())?;
        drive(&mut self.pipe, &first, |frame| op.receive(frame)).await?;
        let (outcome, log) = op.finish(|old, new| {
            old == &self.identity
                && new
                    .file
                    .as_deref()
                    .and_then(|file| Path::new(file).canonicalize().ok())
                    .is_some_and(|path| path.starts_with(home))
        })?;
        let Outcome::Changed {
            identity,
            draft: Some(draft),
        } = outcome
        else {
            return Err("missing rollback draft".into());
        };
        if draft.text != "three" {
            return Err("wrong rollback draft".into());
        }
        self.identity = identity;
        self.log = log;
        Ok(())
    }

    async fn change(&mut self, action: Action) -> Result<()> {
        let (mut op, first) = Transition::begin(&mut self.client, self.identity.clone(), action)?;
        drive(&mut self.pipe, &first, |frame| op.receive(frame)).await?;
        let Outcome::Changed {
            identity,
            draft: None,
        } = op.finish()?
        else {
            return Err("session change not confirmed".into());
        };
        self.log = Log::new(&self.client, &identity.session, history::Limits::default())?;
        self.identity = identity;
        Ok(())
    }

    async fn last(&mut self) -> Result<Choice> {
        let command = self.client.command("get_fork_messages", json!({}))?;
        self.pipe.send(&line(&command)?).await?;
        let data = response(&mut self.client, &mut self.pipe).await?;
        let entry = choices(&data)?.pop().ok_or("missing native fork choice")?;
        if entry.entry != "33333333" || entry.text != "three" {
            return Err("unexpected user message".into());
        }
        Ok(entry)
    }

    async fn refresh(&mut self) -> Result<()> {
        let (mut read, first) = self.log.refresh(&mut self.client)?;
        drive(&mut self.pipe, &first, |frame| read.receive(frame)).await
    }

    async fn check(&mut self, expected: &[&str]) -> Result<()> {
        self.refresh().await?;
        let history = self.log.transcript()?;
        if !history
            .messages
            .iter()
            .map(|item| item.text.as_str())
            .eq(expected.iter().copied())
        {
            return Err("unexpected retained history".into());
        }
        Ok(())
    }
}
