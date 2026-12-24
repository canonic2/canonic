//! Finite private script inputs for the isolated Code Mode comparisons.
use canonic_agent_kit::opencode::{
    approval::Check,
    definitions::Resource,
    tools::{
        Error,
        execute::files::{Backend, Body, Change, Context, Handle, Kind, Stat},
    },
};
use std::{
    collections::BTreeMap,
    io::{Cursor, Read},
};

#[derive(Default)]
pub(super) struct Memory {
    pub(super) limit: Option<u64>,
    pub(super) data: BTreeMap<String, Vec<u8>>,
    pub(super) checks: Vec<(String, String)>,
}

impl Backend for Memory {
    fn read_limit(&self) -> u64 {
        self.limit.unwrap_or(50 * 1024 * 1024)
    }

    fn allow(&mut self, check: Check<'_>) -> bool {
        let Resource::Literal(path) = check.resource else {
            return false;
        };
        self.checks.push((check.action.into(), path.into()));
        matches!(check.action, "read" | "edit") && path != "denied"
    }

    fn stat(&mut self, path: &str, _: Context<'_>) -> Result<Option<Stat>, Error> {
        Ok(self.data.get(path).map(|value| Stat {
            kind: Kind::File,
            size: value.len() as u64,
            modified_ms: 123,
        }))
    }

    fn open(&mut self, handle: &Handle, _: Context<'_>) -> Result<Body, Error> {
        let source = self.data.get(handle.path()).ok_or(Error::Target)?;
        Body::open(handle, source.len() as u64, |window| {
            let mut cursor = Cursor::new(source.clone());
            cursor.set_position(window.offset);
            Ok(Box::new(cursor))
        })
    }

    fn apply(&mut self, path: &str, change: Change<'_>, _: Context<'_>) -> Result<(), Error> {
        let mut temp = Vec::new();
        match change {
            Change::Delete => {
                self.data.remove(path).ok_or(Error::Target)?;
                return Ok(());
            }
            Change::Append(body) => {
                if let Some(old) = self.data.get(path) {
                    temp.extend_from_slice(old);
                }
                body.read_to_end(&mut temp).map_err(|_| Error::Target)?;
            }
            Change::Write(body) => {
                body.read_to_end(&mut temp).map_err(|_| Error::Target)?;
            }
        }
        self.data.insert(path.to_owned(), temp);
        Ok(())
    }
}
