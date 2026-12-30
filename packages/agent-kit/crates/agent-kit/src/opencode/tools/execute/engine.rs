use super::{Call, Cancel, Catalog, Error, Host, Instant, Limits, Reply, Review, Value, json};
use rquickjs::{Context, Function, Runtime};
use url::Url;

pub(super) struct Budget<'a> {
    pub(super) deadline: Instant,
    pub(super) cancel: &'a Cancel,
    bytes: usize,
    calls: usize,
    parallel: usize,
    pub(super) streams: super::files::Streams,
}

impl Budget<'_> {
    fn exhausted(&self) -> bool {
        self.cancel.stopped() || Instant::now() >= self.deadline
    }
    pub(super) fn reserve(&mut self, count: usize) -> Result<(), Error> {
        self.calls = self.calls.checked_sub(count).ok_or(Error::Limit)?;
        self.charge(0)
    }
    pub(super) fn charge(&mut self, bytes: usize) -> Result<(), Error> {
        self.bytes = self.bytes.checked_sub(bytes).ok_or(Error::Limit)?;
        if self.exhausted() {
            return Err(Error::Limit);
        }
        Ok(())
    }
}

pub(super) fn web_url(mut url: Url) -> Result<Url, Error> {
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.host().is_none()
    {
        return Err(Error::Input);
    }
    url.set_fragment(None);
    Ok(url)
}

fn fetch(mut input: Value) -> Result<Call<'static>, Error> {
    let raw = input["url"].as_str().ok_or(Error::Input)?;
    let url = web_url(Url::parse(raw).map_err(|_| Error::Input)?)?;
    if !input["init"].is_object() {
        return Err(Error::Input);
    }
    Ok(Call::Fetch {
        url: url.into(),
        init: input["init"].take(),
    })
}

// Pure conversion for the isolated realm. Never probes the resulting path.
fn file_path(raw: &str) -> Option<String> {
    let url = Url::parse(raw).ok()?;
    let encoded = url.path().to_ascii_lowercase();
    if url.scheme() != "file"
        || encoded.contains("%2f")
        || (cfg!(windows) && encoded.contains("%5c"))
    {
        return None;
    }
    url.to_file_path().ok()?.into_os_string().into_string().ok()
}

impl Catalog {
    fn bind(&self, mut request: Value) -> Result<Call<'_>, Error> {
        let input = request.get_mut("input").ok_or(Error::Input)?.take();
        let name = request["name"].as_str().ok_or(Error::Input)?;
        if self.fetch && name == "fetch" {
            return fetch(input);
        }
        let (index, schema) = self.paths.get(name).ok_or(Error::Input)?;
        schema.validate(&input).map_err(|_| Error::Input)?;
        Ok(Call::Tool {
            definition: &self.entries[*index],
            input,
        })
    }

    fn batch(
        &self,
        requests: Vec<Value>,
        budget: &mut Budget<'_>,
        host: &mut impl Host,
        agents: Option<&mut super::agents::Session<'_>>,
    ) -> Result<String, Error> {
        if requests.is_empty() {
            return Err(Error::Backend);
        }
        if requests.len() > budget.parallel {
            return Err(Error::Limit);
        }
        budget.reserve(requests.len())?;
        let mut replies = vec![json!({"ok":false}); requests.len()];
        let mut workers = Vec::new();
        let mut calls = Vec::new();
        let mut local = Vec::new();
        let mut files = Vec::new();
        for (index, mut request) in requests.into_iter().enumerate() {
            if request["name"] == "@file" {
                files.push((index, super::files::Task::parse(request["input"].take())?));
            } else if agents.is_some() && request["name"] == "@agent" {
                workers.push((index, request["input"].take()));
            } else if request["name"] == "fetch"
                && let Some(url) = request["input"]["url"]
                    .as_str()
                    .filter(|s| s.starts_with("opencode:"))
            {
                local.push((
                    index,
                    super::local::Request::prepare(url, &request["input"]["init"])?,
                ));
            } else {
                calls.push((index, self.bind(request)?));
            }
        }
        if (!local.is_empty() && host.local_api().is_none())
            || (files.iter().any(|(_, task)| task.needs_files()) && host.files().is_none())
        {
            return Err(Error::Target);
        }
        let mut accepted = Vec::new();
        let mut positions = Vec::new();
        for (index, call) in calls {
            budget.charge(0)?;
            if host.approve(Review::Nested(&call)) {
                positions.push(index);
                accepted.push(call);
            }
        }
        if !accepted.is_empty() {
            budget.charge(0)?;
            let results = host.dispatch(&accepted, budget.deadline, budget.cancel)?;
            if results.len() != positions.len() {
                return Err(Error::Backend);
            }
            for ((index, call), result) in positions.into_iter().zip(accepted).zip(results) {
                replies[index] = match result {
                    Reply::Value(value) => json!({"ok":true,"value":value}),
                    Reply::Download(response) if matches!(call, Call::Fetch { .. }) => {
                        budget.streams.insert(response)?
                    }
                    Reply::Download(_) => return Err(Error::Backend),
                    Reply::Failed => continue,
                };
            }
        }
        for (index, request) in local {
            let api = host.local_api().ok_or(Error::Target)?;
            if let Reply::Value(value) = request.send(api, budget.deadline, budget.cancel)? {
                replies[index] = json!({"ok":true,"value":value});
            }
        }
        let mut available = budget.bytes;
        for (index, request) in files {
            budget.charge(0)?;
            if let Reply::Value(value) = request.send(host, self.fetch, budget, available)? {
                if let Some(text) = value.as_str() {
                    available = available.checked_sub(text.len()).ok_or(Error::Limit)?;
                }
                replies[index] = json!({"ok":true,"value":value});
            }
        }
        if let Some(session) = agents {
            session.dispatch(workers, budget, &mut replies)?;
        }
        let response = serde_json::to_string(&replies).map_err(|_| Error::Backend)?;
        budget.charge(response.len())?;
        Ok(response)
    }

    pub(super) fn evaluate(
        &self,
        source: super::Source<'_>,
        limits: &Limits,
        cancel: &Cancel,
        host: &mut impl Host,
        deadline: Instant,
        mut agents: Option<super::agents::Session<'_>>,
    ) -> Result<super::Report, Error> {
        let mut budget = Budget {
            deadline,
            cancel,
            bytes: limits.wire_bytes,
            calls: limits.calls,
            parallel: limits.parallel,
            streams: super::files::Streams::default(),
        };
        let mut options = json!({"limit":limits.calls,"fetch":self.fetch || host.local_api().is_some(),"agents":agents.is_some(),
            "files":host.files().is_some(), "names":self.paths.keys().collect::<Vec<_>>()});
        source.configure(&mut options);
        let config = options.to_string();
        budget.charge(config.len())?;
        let runtime = Runtime::new().map_err(|_| Error::Backend)?;
        runtime.set_memory_limit(limits.memory_bytes);
        runtime.set_max_stack_size(256 * 1024);
        let stop = cancel.clone();
        runtime.set_interrupt_handler(Some(Box::new(move || {
            stop.stopped() || Instant::now() >= deadline
        })));
        let context = Context::full(&runtime).map_err(|_| Error::Backend)?;
        let result = context.with(|ctx| {
            let init: Function<'_> = ctx
                .eval(include_str!("runtime.js"))
                .map_err(|_| Error::Backend)?;
            let path = Function::new(ctx.clone(), |raw: String| file_path(&raw))
                .map_err(|_| Error::Backend)?;
            let tick: Function<'_> = init.call((config, path)).map_err(|_| Error::Input)?;
            loop {
                budget.charge(0)?;
                ctx.drain_jobs().map_err(|_| Error::Backend)?;
                let packet: String = tick.call(("",)).map_err(|_| Error::Backend)?;
                budget.charge(packet.len())?;
                let mut value: Value = serde_json::from_str(&packet).map_err(|_| Error::Backend)?;
                if let Some(result) = value.get_mut("result") {
                    let result = result.take();
                    let logs =
                        serde_json::from_value(value["logs"].take()).map_err(|_| Error::Backend)?;
                    return Ok(super::Report {
                        value: result,
                        logs,
                    });
                }
                let Value::Array(requests) = value.get_mut("calls").ok_or(Error::Backend)?.take()
                else {
                    return Err(Error::Backend);
                };
                let reply = self.batch(requests, &mut budget, host, agents.as_mut())?;
                tick.call::<_, ()>((reply,)).map_err(|_| Error::Backend)?;
            }
        });
        if budget.exhausted() {
            return Err(Error::Limit);
        }
        result
    }
}
