//! MCP prompt commands, resources and optional initialization context.
use super::{
    Candidate, Catalog, Check, Client, Error, Exposure, Resource, Server, Status, Transport, Value,
    mcp,
};
use crate::opencode::{approval::mcp_name, commands::words};
use std::collections::{BTreeMap, BTreeSet};

impl Candidate<'_> {
    /// The conventional server namespace. Use bracket access for keys
    /// containing hyphens or beginning with a digit in JavaScript.
    #[must_use]
    pub fn grouped(&self) -> Exposure {
        Exposure::Nested(format!(
            "tools.{}.{}",
            mcp_name(&self.server.name),
            mcp_name(self.name)
        ))
    }
}

/// An untrusted instruction and the active script paths, if any. No text
/// is interpolated or attached to the host's prompts.
pub struct Instructions<'a> {
    pub text: Option<&'a str>,
    pub paths: Vec<&'a str>,
}

impl<W: mcp::Wire> Catalog<'_, mcp::Connection<W>> {
    /// Exclude servers without any exposed tools. Call after applying all
    /// visibility rules. Review the raw text separately before use.
    #[must_use]
    pub fn instructions(&self, server: &str, execute: bool) -> Option<Instructions<'_>> {
        let mut visible = self
            .definitions()
            .filter(|tool| tool.server == server)
            .peekable();
        visible.peek()?;
        let text = self.tools.servers.get(server)?.server()["instructions"].as_str();
        let paths = visible
            .filter_map(|tool| match &tool.exposure {
                Exposure::Nested(path) if execute => Some(path.as_str()),
                _ => None,
            })
            .collect();
        Some(Instructions { text, paths })
    }
}

pub struct Command {
    pub server: String,
    pub name: String,
    pub definition: Value,
}

pub struct Prompt<'a> {
    pub command: &'a Command,
    pub arguments: &'a BTreeMap<String, String>,
}

pub struct Resources<'a> {
    pub files: Option<&'a BTreeMap<String, Value>>,
    pub templates: Option<&'a BTreeMap<String, Value>>,
}

impl<'a, T: Transport> Catalog<'a, T> {
    /// Bind only prompt and resource access, without requiring a tools list.
    /// Discover the catalogs of interest before registration.
    ///
    /// # Errors
    /// Rejects unready, unnamed or duplicate servers.
    pub fn bind_library(
        &mut self,
        server: &Server,
        client: &'a mut Client<T>,
    ) -> Result<(), Error> {
        if server.status != Status::Connected {
            return Err(Error::Target);
        }
        self.tools
            .bind_with_metadata(
                &server.name,
                client,
                &[],
                &canonic_mcp_kit::Metadata::default(),
            )
            .map_err(|_| Error::Input)
    }

    /// Select listed prompt commands. Pass application and local command
    /// names without the initial slash. Reject collisions as a unit.
    ///
    /// # Errors
    /// Refuses a missing list, duplicate normalized IDs or invalid declarations.
    pub fn select_prompts<'s>(
        &mut self,
        server: &str,
        reserved: impl IntoIterator<Item = &'s str>,
        mut select: impl FnMut(&str, &Value) -> bool,
    ) -> Result<(), Error> {
        let client = self.tools.servers.get(server).ok_or(Error::Target)?;
        let prompts = client.catalog(mcp::Catalog::Prompts).ok_or(Error::Target)?;
        let reserved: BTreeSet<_> = reserved.into_iter().collect();
        let mut added = BTreeMap::new();
        for (name, entry) in prompts {
            let id = format!("{}:{}", mcp_name(server), mcp_name(name));
            if !select(&id, entry) {
                continue;
            }
            if reserved.contains(id.as_str())
                || self.commands.contains_key(&id)
                || added.contains_key(&id)
            {
                return Err(Error::Conflict);
            }
            mcp::prompt_arguments(entry).map_err(|_| Error::Input)?;
            added.insert(
                id,
                Command {
                    server: server.into(),
                    name: name.clone(),
                    definition: entry.clone(),
                },
            );
        }
        self.commands.append(&mut added);
        Ok(())
    }

    #[must_use]
    pub fn commands(&self) -> &BTreeMap<String, Command> {
        &self.commands
    }

    pub(super) fn prune_commands(&mut self) {
        self.commands.retain(|_, command| {
            self.tools
                .servers
                .get(&command.server)
                .and_then(|client| client.catalog(mcp::Catalog::Prompts))
                .is_some()
        });
    }

    /// Map quoted arguments in declaration order. The caller decides how
    /// to interpret the returned messages and never needs to execute text.
    ///
    /// # Errors
    /// Refuses stale commands, invalid arguments, denied disclosure and failed replies.
    pub fn prompt(
        &mut self,
        id: &str,
        args: &str,
        approve: impl FnOnce(Prompt<'_>) -> bool,
    ) -> Result<Value, Error> {
        let command = self.commands.get(id).ok_or(Error::Target)?;
        let client = self
            .tools
            .servers
            .get_mut(&command.server)
            .ok_or(Error::Target)?;
        let entry = client
            .catalog(mcp::Catalog::Prompts)
            .and_then(|items| items.get(&command.name))
            .filter(|entry| *entry == &command.definition)
            .ok_or(Error::Target)?;
        if args.len() >= crate::relay::FRAME_BYTES || args.contains('\0') {
            return Err(Error::Limit);
        }
        let values = words(args).map_err(|_| Error::Input)?;
        let parameters = entry["arguments"].as_array().map_or(&[][..], Vec::as_slice);
        if values.len() > parameters.len()
            || parameters[values.len()..]
                .iter()
                .any(|arg| arg["required"] == true)
        {
            return Err(Error::Input);
        }
        let arguments = parameters
            .iter()
            .zip(values)
            .map(|(arg, value)| Ok((arg["name"].as_str().ok_or(Error::Input)?.to_owned(), value)))
            .collect::<Result<_, Error>>()?;
        if !approve(Prompt {
            command,
            arguments: &arguments,
        }) {
            return Err(Error::Target);
        }
        let result = client
            .prompt(&command.name, &arguments)
            .map_err(|_| Error::Backend);
        self.prune_commands();
        result
    }

    /// Review the server before returning its current files and templates.
    ///
    /// # Errors
    /// Refuses denied requests and absent or expired catalogs.
    pub fn resources(
        &self,
        server: &str,
        approve: impl FnOnce(Check<'_>) -> bool,
    ) -> Result<Resources<'_>, Error> {
        let client = self.tools.servers.get(server).ok_or(Error::Target)?;
        let files = client.catalog(mcp::Catalog::Resources);
        let templates = client.catalog(mcp::Catalog::Templates);
        if (files.is_none() && templates.is_none())
            || !approve(Check {
                action: "opencode_list_mcp_resources",
                resource: Resource::Literal(server),
                remember: None,
            })
        {
            return Err(Error::Target);
        }
        Ok(Resources { files, templates })
    }

    /// Check the server and exact listed URI independently of list access.
    ///
    /// # Errors
    /// Refuses expired catalogs, unlisted resources, denial and failed reads.
    pub fn read(
        &mut self,
        server: &str,
        uri: &str,
        approve: impl FnOnce(Check<'_>) -> bool,
    ) -> Result<Value, Error> {
        let client = self.tools.servers.get_mut(server).ok_or(Error::Target)?;
        if !client
            .catalog(mcp::Catalog::Resources)
            .is_some_and(|files| files.contains_key(uri))
        {
            return Err(Error::Target);
        }
        permit_read(server, uri, approve)?;
        let result = client.read(uri).map_err(|_| Error::Backend);
        self.prune_commands();
        result
    }
    /// Resolve one listed template under application policy, validating and
    /// reviewing the complete URI before the request goes out.
    ///
    /// # Errors
    /// Refuses unlisted templates, invalid URIs, denial and failed reads.
    pub fn read_template(
        &mut self,
        server: &str,
        template: &str,
        resolve: impl FnOnce(&Value) -> Result<String, Error>,
        approve: impl FnOnce(Check<'_>) -> bool,
    ) -> Result<Value, Error> {
        let client = self.tools.servers.get_mut(server).ok_or(Error::Target)?;
        let entry = client
            .catalog(mcp::Catalog::Templates)
            .and_then(|all| all.get(template))
            .ok_or(Error::Target)?;
        let uri = resolve(entry)?;
        canonic_mcp_kit::resource::validate_uri(&uri).map_err(|_| Error::Input)?;
        permit_read(server, &uri, approve)?;
        let result = client.contents(&uri).map_err(|_| Error::Backend);
        self.prune_commands();
        result
    }
}

fn permit_read(
    server: &str,
    uri: &str,
    approve: impl FnOnce(Check<'_>) -> bool,
) -> Result<(), Error> {
    let target = format!("{server}:{uri}");
    if approve(Check {
        action: "opencode_read_mcp_resource",
        resource: Resource::Literal(&target),
        remember: None,
    }) {
        Ok(())
    } else {
        Err(Error::Target)
    }
}
