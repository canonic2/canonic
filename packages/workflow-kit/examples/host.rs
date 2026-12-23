//! A second, small host for the checked-in packing example. It accepts
//! only two known interpreters and the literal scripts in that file.
//! For arbitrary workflows use an isolated launcher with process-tree cleanup.
use canonic_workflow_kit::{
    Action, Capability, Completion, Event, Language, Map, Source, Value, Workflow, script,
};
use std::error::Error;
use std::io::{Read, Seek, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn main() -> Result<()> {
    println!("{}", serde_json::to_string_pretty(&packing_list()?)?);
    Ok(())
}

fn packing_list() -> Result<Value> {
    let plan = Workflow::parse(include_str!("portable.yml"))?;
    let mut run = plan.start(Map::new(), &[Capability::Node, Capability::Python].into())?;
    let start = Instant::now();
    let elapsed = || u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    loop {
        match run.poll(elapsed())? {
            Event::Dispatch(request) => {
                let Action::Script {
                    language,
                    source: Source::Inline(source),
                    interpreter,
                    input,
                } = request.action
                else {
                    return Err("unexpected request".into());
                };
                let binary = match (language, interpreter.as_str()) {
                    (Language::Python, "python3") if cfg!(windows) => "python",
                    (Language::Python, "python3") => "python3",
                    (Language::Node, "node") => "node",
                    _ => return Err("unknown interpreter".into()),
                };
                let data = script::Prepared::new(language, &source, &input, request.ticket.into())?;
                let deadline = start
                    + Duration::from_millis(request.deadline_ms.ok_or("script needs a deadline")?);
                let output = invoke(binary, &data, deadline)?;
                run.complete(request.ticket, elapsed(), Completion::Success(output))?;
            }
            Event::Waiting { until_ms } => std::thread::sleep(Duration::from_millis(
                until_ms
                    .ok_or("unexpected approval")?
                    .saturating_sub(elapsed()),
            )),
            Event::Complete(value) => return Ok(value),
            Event::Failed(error) => return Err(error.into()),
        }
    }
}

fn invoke(binary: &str, script: &script::Prepared, deadline: Instant) -> Result<Value> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(format!("program.{}", script.extension));
    std::fs::write(&path, &script.source)?;
    let mut log = tempfile::tempfile()?;
    let mut program = Command::new(binary);
    program
        .current_dir(dir.path())
        .arg(path)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(log.try_clone()?);
    for key in ["PATH", "SystemRoot", "PATHEXT"] {
        if let Some(value) = std::env::var_os(key) {
            program.env(key, value);
        }
    }
    let mut child = program.spawn()?;
    let input = child
        .stdin
        .take()
        .ok_or("missing stdin")?
        .write_all(&script.stdin);
    loop {
        if let Some(status) = child.try_wait()? {
            input?;
            if !status.success() {
                return Err("script failed".into());
            }
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            child.wait()?;
            return Err("script timed out".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    log.rewind()?;
    let mut bytes = Vec::new();
    log.take(16 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
    let output = script.decode(bytes)?;
    std::io::stderr().write_all(&output.stdout)?;
    Ok(output.result)
}

#[cfg(test)]
mod tests {
    #[test]
    fn portable_scripts() -> super::Result<()> {
        assert_eq!(
            super::packing_list()?,
            serde_json::json!({"labels":[
                {"item":"milk","count":4},{"item":"tea","count":3}
            ]})
        );
        Ok(())
    }
}
