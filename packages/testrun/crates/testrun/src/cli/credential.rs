//! Website logins for this user, through Connection Kit's shared command.
use super::presentation;
use crate::error::{Error, Result};
use crate::logins::{self, Windows};
use canonic_connection_kit::setup::{self, Command, Reply};
use canonic_mcp_kit::page::{Error as PageError, Position, Scope};
use serde_json::{Value, json};

pub(super) fn run(mut command: Command, machine: bool) -> Result<()> {
    let pages = crate::pagination::scope("credential.list", &())?;
    if let Command::List { cursor, .. } = &mut command {
        *cursor = cursor
            .take()
            .map(|cursor| position(&pages, &cursor))
            .transpose()?;
    }
    let terminal = !machine && super::setup::interactive();
    let reply = logins::saved()
        .and_then(|saved| setup::run(command, &saved, &Windows, terminal))
        .map_err(|error| failure(&error))?;
    let mut data = data(&reply, &pages)?;
    let note = super::storage::offline_note();
    if let Some(note) = &note {
        data["note"] = json!(note);
    }
    if machine {
        return presentation::print_result(data, true, "Logins");
    }
    presentation::text(&reply.text(), &data)?;
    if let Some(note) = note {
        presentation::line(&note)?;
    }
    match reply {
        Reply::Several { failed, .. } if failed > 0 => Err(presentation::batch_failed()),
        _ => Ok(()),
    }
}

fn failure(error: &setup::Error) -> Error {
    Error::new(&error.code().to_ascii_uppercase(), error.to_string())
}

/// The position in the list that one of Testrun's cursors holds.
fn position(pages: &Scope, cursor: &str) -> Result<String> {
    let Position::Keyset(key) = pages.decode(cursor)? else {
        return Err(PageError::InvalidCursor.into());
    };
    Ok(String::from_utf8(key).map_err(|_| PageError::InvalidCursor)?)
}

/// The reply in Testrun's format for pages and for several items.
fn data(reply: &Reply, pages: &Scope) -> Result<Value> {
    if let Reply::Page { logins, next } = reply {
        let cursor = next
            .as_ref()
            .map(|name| pages.encode(&Position::Keyset(name.clone().into_bytes())))
            .transpose()?;
        return Ok(json!({"logins": logins, "nextCursor": cursor}));
    }
    let mut data = serde_json::to_value(reply).expect("Login replies serialize");
    if let Reply::Several { results, .. } = reply {
        data["batch"] = json!(true);
        for (index, outcome) in results.iter().enumerate() {
            if let Some(error) = &outcome.error {
                let error = Error::new(&error.code.to_ascii_uppercase(), &error.message);
                data["results"][index]["error"] = json!(error);
            }
        }
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::CommandLine;
    use clap::Parser;

    #[test]
    fn credential_commands_parse_and_offer_no_password_argument() {
        for args in [
            vec!["credential", "add", "bank"],
            vec!["credential", "add", "bank", "--site", "bank.example"],
            vec!["credential", "list", "--limit", "2", "--json"],
            vec!["credential", "test", "bank"],
            vec!["credential", "test", "bank", "shop"],
            vec!["credential", "remove", "bank", "shop", "--yes"],
        ] {
            let args = std::iter::once("testrun").chain(args);
            assert!(CommandLine::try_parse_from(args).is_ok());
        }
        let refused = ["testrun", "credential", "add", "bank", "--password", "x"];
        assert!(CommandLine::try_parse_from(refused).is_err());
    }

    #[test]
    fn a_page_continues_with_an_opaque_cursor_for_this_list_only() {
        let pages = crate::pagination::scope("credential.list", &()).unwrap();
        let page = |next: Option<&str>| Reply::Page {
            logins: vec![],
            next: next.map(str::to_owned),
        };
        let first = data(&page(Some("bank.json")), &pages).unwrap();
        let cursor = first["nextCursor"].as_str().unwrap();
        assert_eq!(position(&pages, cursor).unwrap(), "bank.json");
        assert_eq!(
            data(&page(None), &pages).unwrap(),
            json!({"logins": [], "nextCursor": null})
        );

        let other = crate::pagination::scope("target_list", &()).unwrap();
        for (pages, cursor) in [(&other, cursor), (&pages, "bank.json")] {
            assert_eq!(position(pages, cursor).unwrap_err().code, "invalid_cursor");
        }
    }

    #[test]
    fn several_logins_use_the_shared_batch_format() {
        let pages = crate::pagination::scope("credential.list", &()).unwrap();
        let reply = Reply::Several {
            total: 1,
            succeeded: 0,
            failed: 1,
            results: vec![setup::Outcome {
                item: "gone".into(),
                ok: false,
                data: None,
                error: Some(setup::Failure {
                    code: "credential_not_found",
                    message: "there is no login".into(),
                }),
            }],
        };
        let data = data(&reply, &pages).unwrap();
        assert_eq!(data["batch"], true);
        assert_eq!(data["results"][0]["error"]["code"], "CREDENTIAL_NOT_FOUND");
        let printed = presentation::print_result(data, true, "Logins");
        assert_eq!(printed.unwrap_err().code, "CLI_RESULT_FAILED");
    }

    #[test]
    fn failures_keep_the_codes_that_select_an_exit_status() {
        for (error, code) in [
            (setup::Error::Cancelled, "SETUP_CANCELLED"),
            (setup::Error::InvalidPage, "INVALID_ARGUMENT"),
        ] {
            assert_eq!(failure(&error).code, code);
        }
    }
}
