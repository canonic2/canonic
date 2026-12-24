//! Native console leases and keyboard interaction in a private Windows `ConPTY`.
use canonic_tui_kit::{
    composer::{Composer, EditorResult, run_editor_program},
    picker::Choice,
    ratatui::widgets::Paragraph,
    runtime::{Capabilities, InlineOptions, InlineSession, TerminalSession, prompts},
};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
    sync::{Arc, Mutex, PoisonError},
    thread::JoinHandle,
    time::{Duration, Instant},
};

const FIXTURE: &str = "windows_terminal::console_fixture";
/// The console record that ends `€` typed as an Alt code: Alt released, carrying
/// the character. Its fields do not depend on the active keyboard layout.
const ALT_CODE_EURO: &str = "\x1b[18;56;8364;0;0;1_";

fn modes() -> (u32, u32) {
    (
        winapi_util::console::mode(io::stdin()).expect("fixture console input mode"),
        winapi_util::console::mode(io::stdout()).expect("fixture console output mode"),
    )
}

#[test]
#[ignore = "owned ConPTY subprocess of the native_windows tests"]
fn console_fixture() {
    let root = std::env::var_os("TUI_WINDOWS_FIXTURE_ROOT").unwrap();
    let root = Path::new(&root);
    let (input, output) = modes();
    winapi_util::console::set_mode(io::stdout(), output & !0x0004).unwrap();
    let original = modes();
    let result = match std::env::var("TUI_WINDOWS_FIXTURE").unwrap().as_str() {
        "lease" => lease(root, original),
        "mark" => mark(),
        "select" => select(),
        "line" => line(),
        "composer" => composer(),
        scenario => panic!("unknown fixture scenario {scenario}"),
    };
    assert_eq!(modes(), original);
    winapi_util::console::set_mode(io::stdin(), input).unwrap();
    winapi_util::console::set_mode(io::stdout(), output).unwrap();
    fs::write(root.join("result"), result).unwrap();
}

fn lease(root: &Path, original: (u32, u32)) -> String {
    let mut lease = TerminalSession::open_input().unwrap();
    assert!(TerminalSession::open_input().is_err());
    let drafts = root.join("Acme drafts");
    fs::create_dir(&drafts).unwrap();
    let mut composer = Composer::default();
    composer.set_text("original");
    let request = composer.begin_editor("Acme editor").unwrap();
    for (mode, returned) in [("save", true), ("fail", false)] {
        let (resumed, edited) = lease.handoff(|| {
            assert_eq!(modes(), original);
            run_editor_program(
                &request,
                &std::env::current_exe()?,
                &super::composer_host::editor_arguments(mode),
                &drafts,
                65_536,
            )
        });
        assert_eq!(matches!(edited.unwrap(), EditorResult::Text(_)), returned);
        assert_eq!(fs::read_dir(&drafts).unwrap().count(), 0);
        lease = resumed.unwrap();
        assert_ne!(modes().1 & 0x0004, 0);
    }
    lease.close().unwrap();
    assert_eq!(modes(), original);
    let options = InlineOptions {
        height: 6,
        capabilities: Capabilities {
            cursor: true,
            alternate: true,
        },
    };
    let mut inline = InlineSession::open(options).unwrap();
    inline.print_before("Acme checkpoint").unwrap();
    inline.enter_alternate().unwrap();
    let paused = inline.pause().unwrap();
    assert_eq!(modes(), original);
    paused.resume().unwrap().finish("").unwrap();
    assert_eq!(modes(), original);
    let unwind = std::panic::catch_unwind(|| {
        let _lease = TerminalSession::open_input().unwrap();
        panic!("owned unwind fixture");
    });
    assert!(unwind.is_err());
    "restored".into()
}

fn choices() -> Vec<Choice> {
    vec![
        Choice::new("first", "Acme first"),
        Choice::new("second", "Acme second"),
    ]
}
fn mark() -> String {
    prompts::choose_many(
        "Acme selection",
        "Choose the first fixture",
        choices(),
        &[],
        1,
        "continue",
    )
    .unwrap()
    .map_or_else(|| "cancelled".into(), |marked| marked.join(","))
}
fn select() -> String {
    prompts::choose_choices("Acme selection", "", choices(), Some("first"))
        .unwrap()
        .unwrap_or_else(|| "cancelled".into())
}
fn line() -> String {
    let mut text = String::new();
    let answer = prompts::read("Acme name", &mut text, false, 100, &mut |_| Ok(())).unwrap();
    assert_eq!(answer, prompts::Answer::Submitted);
    text
}
fn composer() -> String {
    let mut terminal = TerminalSession::open().unwrap();
    let mut composer = Composer::default();
    loop {
        let shown = format!("Acme composer\n{}", composer.editor().text());
        terminal
            .draw(|frame| frame.render_widget(Paragraph::new(shown), frame.area()))
            .unwrap();
        let event = terminal.poll(Duration::from_millis(100)).unwrap();
        if let Some(submission) = event.and_then(|event| composer.update(&event)) {
            terminal.close().unwrap();
            return submission.text;
        }
    }
}

struct Console {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    master: Option<Box<dyn MasterPty + Send>>,
    writer: Option<Box<dyn Write + Send>>,
    reader: Option<JoinHandle<()>>,
    output: Arc<Mutex<Vec<u8>>>,
}
impl Console {
    fn start(command: CommandBuilder) -> Self {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 30,
                cols: 100,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut reader = pair.master.try_clone_reader().unwrap();
        let writer = pair.master.take_writer().unwrap();
        let child = pair.slave.spawn_command(command).unwrap();
        drop(pair.slave);
        let output = Arc::new(Mutex::new(Vec::new()));
        let captured = output.clone();
        let reader = std::thread::spawn(move || {
            let mut buffer = [0_u8; 4096];
            while let Ok(count) = reader.read(&mut buffer) {
                if count == 0 {
                    break;
                }
                let mut output = captured.lock().unwrap_or_else(PoisonError::into_inner);
                output.extend_from_slice(&buffer[..count]);
                assert!(output.len() <= 1_048_576, "bounded console capture");
            }
        });
        Self {
            child,
            master: Some(pair.master),
            writer: Some(writer),
            reader: Some(reader),
            output,
        }
    }
    fn output(&self) -> Vec<u8> {
        self.output
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
    /// Wait until the program has drawn its response to the last keys, or a second for
    /// keys that change nothing. Keys read together are a paste, and a busy machine can
    /// hold the program up longer than any fixed pause.
    fn settle(&self, drawn: usize) {
        let deadline = Instant::now() + Duration::from_secs(1);
        let (mut length, mut quiet) = (drawn, Instant::now());
        while Instant::now() < deadline
            && (length == drawn || quiet.elapsed() < Duration::from_millis(150))
        {
            std::thread::sleep(Duration::from_millis(10));
            let current = self.output().len();
            if current != length {
                (length, quiet) = (current, Instant::now());
            }
        }
    }
    fn send(&mut self, keys: &str) {
        let writer = self.writer.as_mut().unwrap();
        writer.write_all(keys.as_bytes()).unwrap();
        writer.flush().unwrap();
    }
}
impl Drop for Console {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.writer.take();
        self.master.take();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

/// Text without control sequences or blanks: `ConPTY` can move over blanks.
fn visible(output: &[u8]) -> String {
    let output = String::from_utf8_lossy(output);
    let mut characters = output.chars();
    let mut text = String::new();
    while let Some(character) = characters.next() {
        if character != '\x1b' {
            if !character.is_whitespace() && !character.is_control() {
                text.push(character);
            }
            continue;
        }
        match characters.next() {
            Some('[') => {
                characters.find(|c| ('\x40'..='\x7e').contains(c));
            }
            Some(']') => {
                characters.find(|c| *c == '\x07' || *c == '\\');
            }
            _ => {}
        }
    }
    text
}

/// Run a console program, sending each step's keys once its text appears after the
/// previous step. Returns everything the program showed.
fn run(command: CommandBuilder, steps: &[(&str, &str)]) -> String {
    let mut console = Console::start(command);
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut answered_queries = 0;
    let mut steps = steps.iter();
    let mut step = steps.next();
    let mut frame = 0;
    let status = loop {
        if let Some(status) = console.child.try_wait().unwrap() {
            break status;
        }
        let output = console.output();
        assert!(
            Instant::now() < deadline,
            "owned native console timed out before {step:?}: {}",
            String::from_utf8_lossy(&output)
        );
        // ConPTY asks its terminal host for the initial cursor position
        // before it starts the client. This private empty terminal starts
        // at row/column one; answer as its terminal emulator would.
        let queries = output
            .windows(4)
            .filter(|bytes| *bytes == b"\x1b[6n")
            .count();
        assert!(queries <= 16, "unexpected cursor-query loop");
        while answered_queries < queries {
            console.send("\x1b[1;1R");
            answered_queries += 1;
        }
        if let Some((shown, keys)) = step
            && visible(&output[frame..]).contains(shown)
        {
            frame = output.len();
            console.send(keys);
            step = steps.next();
            console.settle(frame);
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let output = console.output();
    assert!(status.success(), "{}", String::from_utf8_lossy(&output));
    assert_eq!(step, None, "{}", String::from_utf8_lossy(&output));
    visible(&output)
}

fn fixture(scenario: &str, steps: &[(&str, &str)]) -> String {
    let root = assert_fs::TempDir::new().unwrap();
    let mut command = CommandBuilder::new(std::env::current_exe().unwrap());
    command.args([
        "--exact",
        FIXTURE,
        "--ignored",
        "--nocapture",
        "--color",
        "never",
    ]);
    command.env("TUI_WINDOWS_FIXTURE_ROOT", root.path());
    command.env("TUI_WINDOWS_FIXTURE", scenario);
    command.env_remove("TERM");
    run(command, steps);
    fs::read_to_string(root.path().join("result")).unwrap()
}

#[test]
fn native_windows_leases_and_editor_handoff_restore_console_modes() {
    assert_eq!(fixture("lease", &[]), "restored");
}

#[test]
fn native_windows_picker_accepts_a_typed_filtered_selection() {
    let steps = [("Acmeselection", "first"), ("", " "), ("", "\r")];
    assert_eq!(fixture("mark", &steps), "first");
}

#[test]
fn native_windows_line_field_receives_alt_code_symbols_once() {
    // The console turns a symbol the layout lacks into an Alt code by itself.
    let steps = [
        ("Acmename", ALT_CODE_EURO),
        ("€", "x"),
        ("x", "€"),
        ("€", "\r"),
    ];
    assert_eq!(fixture("line", &steps), "€x€");
}

#[test]
fn native_windows_paste_never_confirms_a_prompt() {
    for paste in [
        "first\r\n",
        "first\n",
        "y\r",
        "\r\n",
        "\x1b[200~first\r\n\x1b[201~",
    ] {
        let steps = [("Acmeselection", paste), ("", "\x03")];
        assert_eq!(fixture("select", &steps), "cancelled", "{paste:?}");
    }
    assert_eq!(fixture("select", &[("Acmeselection", "\r")]), "first");
}

#[test]
fn native_windows_multiline_paste_enters_the_composer_as_text() {
    for paste in [
        "one\r\ntwo\r\nthree",
        "one\ntwo\nthree",
        "\x1b[200~one\r\ntwo\nthree\x1b[201~",
    ] {
        let steps = [("Acmecomposer", paste), ("three", "\r")];
        assert_eq!(fixture("composer", &steps), "one\ntwo\nthree", "{paste:?}");
    }
}

#[cfg(feature = "gallery")]
fn gallery(term: Option<&str>, steps: &[(&str, &str)]) -> String {
    let mut command = CommandBuilder::new(assert_cmd::cargo::cargo_bin!("tui-gallery"));
    command.args(["--inline", "--component", "inline-composition"]);
    match term {
        Some(term) => command.env("TERM", term),
        None => command.env_remove("TERM"),
    }
    run(command, steps)
}

#[cfg(feature = "gallery")]
#[test]
fn native_windows_inline_gallery_is_interactive_without_term() {
    let shown = gallery(None, &[("DeployAPIonly", "\x1b[B"), ("", "\r")]);
    assert!(shown.contains("hostoutputafterinlineresult"), "{shown}");
    assert!(shown.contains("preview→DeployAPIonly"), "{shown}");
    assert!(!shown.contains("inlineunavailable"), "{shown}");
}

#[cfg(feature = "gallery")]
#[test]
fn native_windows_inline_gallery_falls_back_without_cursor_control() {
    let shown = gallery(Some("dumb"), &[("nodefault:", "3\r")]);
    assert!(shown.contains("inlineunavailable"), "{shown}");
    assert!(shown.contains("cancelled"), "{shown}");
}
