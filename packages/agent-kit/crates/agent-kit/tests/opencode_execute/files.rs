use super::*;
use canonic_agent_kit::opencode::tools::execute::files::Backend;
use serde_json::Value;

#[derive(Default)]
struct Session {
    app: App,
    fs: storage::Memory,
}

impl Host for Session {
    fn files(&mut self) -> Option<&mut dyn Backend> {
        Some(&mut self.fs)
    }

    fn approve(&mut self, review: Review<'_>) -> bool {
        self.app.approve(review)
    }

    fn dispatch(
        &mut self,
        calls: &[Call<'_>],
        deadline: Instant,
        cancel: &Cancel,
    ) -> Result<Vec<Reply>, Error> {
        self.app.dispatch(calls, deadline, cancel)
    }
}

fn run(host: &mut Session, source: &str) -> Result<Value, Error> {
    catalog(false).run(source, &limits(), &Cancel::default(), host)
}

#[test]
fn construction_is_lazy_and_handles_are_explicit_per_realm() {
    let mut host = Session::default();
    let script = r"
        const ref = file('~/a').slice(2)
        const bad = [null, '', 1, {}, new URL('https://example.com/')].map(value => {
          try { file(value); return false } catch (e) { return e instanceof TypeError }
        })
        return [ref.path, Object.keys(ref).sort(), bad.every(Boolean)]
    ";
    assert_eq!(
        run(&mut host, script).unwrap(),
        json!([
            "~/a",
            [
                "append", "bytes", "delete", "exists", "json", "path", "slice", "stat", "text",
                "write"
            ],
            true
        ])
    );
    let url = if cfg!(windows) {
        "file:///C:/sample%20file"
    } else {
        "file:///sample%20file"
    };
    let script = format!("return file(new URL('{url}')).path");
    assert!(
        run(&mut host, &script)
            .unwrap()
            .as_str()
            .unwrap()
            .ends_with("sample file")
    );
    assert_eq!(host.fs.checks, Vec::<(String, String)>::new());
    assert_eq!(run(&mut host, "const file = 42; return file").unwrap(), 42);
    let absent = catalog(false)
        .run(
            "return typeof file",
            &limits(),
            &Cancel::default(),
            &mut App::default(),
        )
        .unwrap();
    assert_eq!(absent, "undefined");
}

#[test]
fn slices_resolve_against_current_bytes_and_stat_always_describes_the_whole_file() {
    let mut host = Session::default();
    let result = run(
        &mut host,
        r"
        const f = file('item')
        const part = f.slice(1.9, Infinity).slice(-3, -1)
        const before = [await part.stat(), await f.exists()]
        const size = await f.write('012345')
        const text = await part.text()
        await f.append(new Uint8Array([54, 55]).buffer)
        return [before, size, text, [...await part.bytes()], await part.stat(),
                await f.slice(6,2).text(), await f.slice(NaN,2).text(), await part.exists()]
    ",
    )
    .unwrap();
    assert_eq!(
        result,
        json!([[null,false],6,"34",[53,54],{"type":"file","size":8,"mtimeMs":123},"","01",true])
    );
}

#[test]
fn copying_a_range_and_self_appending_preserve_binary_and_avoid_wire_materialization() {
    let mut host = Session::default();
    host.fs.data.insert("large".into(), vec![255; 100_000]);
    let result = run(
        &mut host,
        r"
        const f = file('out')
        const copied = await f.write(file('large').slice(1, -1))
        const appended = await f.append(f)
        await f.write(f.slice(-3))
        await f.append(new Uint8Array([0,1]))
        const bytes = [...await f.bytes()]
        await f.delete()
        return [copied, appended, bytes, await f.exists()]
    ",
    )
    .unwrap();
    assert_eq!(
        result,
        json!([99_998, 99_998, [255, 255, 255, 0, 1], false])
    );
    assert!(!host.fs.data.contains_key("out"));
    assert!(matches!(
        run(&mut host, "return file('large').bytes()"),
        Err(Error::Limit)
    ));
}

#[test]
fn failed_access_does_not_commit_or_expose_prior_values() {
    let mut host = Session::default();
    host.fs.data.insert("denied".into(), b"private".to_vec());
    let result = run(
        &mut host,
        r#"
        const f = file('work')
        await f.write({ text: async () => '{"k":true}' })
        const part = f.slice(0, 1)
        const errors = []
        for (const attempt of [
          () => f.write(file('denied')), () => file('denied').exists(),
          () => file('denied').delete(), () => part.write('x'),
          () => part.append('x'), () => part.delete(), () => file('unknown').text()
        ]) {
          try { await attempt() } catch (e) { errors.push(String(e)) }
        }
        return [errors.length, errors.join('').includes('private'), await f.json()]
    "#,
    )
    .unwrap();
    assert_eq!(result, json!([7,false,{"k":true}]));
    assert_eq!(host.fs.data["denied"], b"private");
    assert_eq!(
        host.fs
            .checks
            .iter()
            .filter(|(op, name)| op == "edit" && name == "work")
            .count(),
        2
    );
}
