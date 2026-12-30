//! A bounded Pi entry graph. The append cursor and selected leaf can move independently.
use super::{Error, Result, Session, Value, Window, field};
use crate::dispatch::history::{Format, Header, Limits, Transcript};

pub(crate) struct LivePi {
    limits: Limits,
    graph: Session,
    session: String,
    bytes: u64,
    title: Option<String>,
    cursor: Option<String>,
    leaf: Option<(String, usize)>,
    marks: Vec<Mark>,
}

enum Mark {
    Other,
    Label,
    // A non-text user input has no portable Message. Keep its timestamp
    // for checkpoint selection even when no text is suitable for replay.
    User(Option<String>),
}

pub(crate) struct NativeEntry<'a> {
    pub(crate) id: &'a str,
    pub(crate) user: bool,
    pub(crate) label: bool,
    pub(crate) timestamp: Option<&'a str>,
}

fn id(value: &Value) -> Result<&str> {
    let name = value.as_str().ok_or(Error::Malformed)?;
    if name.is_empty()
        || name.trim() != name
        || name.len() > 1024
        || name.contains(char::is_control)
    {
        return Err(Error::Malformed);
    }
    Ok(name)
}

impl LivePi {
    pub(crate) fn new(session: &str, limits: Limits) -> Result<Self> {
        if session.is_empty() || session.trim() != session || session.contains(char::is_control) {
            return Err(Error::Identity);
        }
        if limits.messages == 0 || session.len() > limits.retained_bytes {
            return Err(Error::Limit);
        }
        Ok(Self {
            limits,
            graph: Session::default(),
            session: session.into(),
            bytes: 0,
            title: None,
            cursor: None,
            leaf: None,
            marks: Vec::new(),
        })
    }

    pub(crate) fn session(&self) -> &str {
        &self.session
    }

    pub(crate) fn cursor(&self) -> Option<&str> {
        self.cursor.as_deref()
    }

    pub(crate) fn leaf(&self) -> Option<&str> {
        self.leaf.as_ref().map(|(id, _)| id.as_str())
    }

    pub(crate) fn branch(&self) -> impl Iterator<Item = NativeEntry<'_>> {
        let mut ids = vec![""; self.graph.nodes.len()];
        for (name, index) in &self.graph.positions {
            ids[*index] = name;
        }
        self.graph
            .branch(self.leaf.as_ref().map(|(_, index)| *index))
            .into_iter()
            .map(move |index| {
                let mark = &self.marks[index];
                let timestamp = match mark {
                    Mark::User(opaque) => opaque.as_deref().or_else(|| {
                        self.graph.nodes[index]
                            .message
                            .as_ref()?
                            .timestamp
                            .as_deref()
                    }),
                    _ => None,
                };
                NativeEntry {
                    id: ids[index],
                    user: matches!(mark, Mark::User(_)),
                    label: matches!(mark, Mark::Label),
                    timestamp,
                }
            })
    }

    fn window(&self) -> Window {
        let mut window = Window::new(self.limits);
        window.header_bytes = self.session.len();
        window.title.clone_from(&self.title);
        window
    }

    pub(crate) fn transcript(&self) -> Result<Transcript> {
        let mut window = self.window();
        for index in self
            .graph
            .branch(self.leaf.as_ref().map(|(_, index)| *index))
        {
            self.graph.nodes[index].clone().push(&mut window)?;
        }
        window.finish(
            Format::Pi,
            Header {
                id: Some(self.session.clone()),
                ..Header::default()
            },
            None,
        )
    }

    // An invalid trailing record must not consume a valid prefix. Session
    // only appends nodes, so rollback does not need another copy of the log.
    pub(crate) fn append(&mut self, data: &Value) -> Result<()> {
        let before = self.graph.nodes.len();
        let cost = self.graph.bytes;
        if let Err(error) = self.apply(data) {
            self.graph.positions.retain(|_, pos| *pos < before);
            self.graph.nodes.truncate(before);
            self.marks.truncate(before);
            self.graph.bytes = cost;
            return Err(error);
        }
        Ok(())
    }

    fn apply(&mut self, data: &Value) -> Result<()> {
        let entries = data["entries"].as_array().ok_or(Error::Malformed)?;
        if self.graph.nodes.len().saturating_add(entries.len()) > self.limits.records {
            return Err(Error::Limit);
        }
        let mut bytes = self.bytes;
        let mut cursor = self.cursor.clone();
        let mut window = self.window();
        for row in entries {
            let size = serde_json::to_vec(row).map_err(|_| Error::Encoding)?.len() as u64;
            bytes = bytes.checked_add(size).ok_or(Error::Limit)?;
            if size > self.limits.record_bytes || bytes > self.limits.bytes {
                return Err(Error::Limit);
            }
            if matches!(field(row, "type"), None | Some("session")) || row.get("parentId").is_none()
            {
                return Err(Error::Malformed);
            }
            cursor = Some(id(&row["id"])?.to_owned());
            self.graph.observe(row, &mut window)?;
            self.marks.push(match field(row, "type") {
                Some("label") => Mark::Label,
                Some("message") if row["message"]["role"] == "user" => {
                    let timestamp = if self
                        .graph
                        .nodes
                        .last()
                        .is_some_and(|node| node.message.is_none())
                    {
                        field(row, "timestamp").map(str::to_owned)
                    } else {
                        None
                    };
                    self.graph.bytes = self
                        .graph
                        .bytes
                        .saturating_add(timestamp.as_ref().map_or(0, String::len));
                    window.check(self.graph.bytes)?;
                    Mark::User(timestamp)
                }
                _ => Mark::Other,
            });
        }
        let leaf = match data.get("leafId") {
            Some(Value::Null) => None,
            Some(value) => {
                let name = id(value)?;
                let index = self.graph.positions.get(name).ok_or(Error::Malformed)?;
                Some((name.to_owned(), *index))
            }
            None => return Err(Error::Malformed),
        };
        self.leaf = leaf;
        self.title = window.title;
        self.bytes = bytes;
        self.cursor = cursor;
        Ok(())
    }
}
