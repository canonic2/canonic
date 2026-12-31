use super::evidence::{IMPLEMENTED, documented};
use super::{Alternate, Home};
use crate::{
    Error, Format, Scope, Surface, SurfaceFile,
    entries::{Auth, Env, Http, Schema, Stdio},
    hosts::{Feature, Surface as Host},
};
use std::path::{Path, PathBuf};

const KILO: &str = "https://kilo.ai/docs/automate/mcp/using-in-cli";
const KILO_SCHEMA: &str = "https://app.kilo.ai/config.json";

pub(super) const SURFACE: Surface = Surface {
    id: "kilo",
    name: "Kilo Code",
    executables: &[],
    project: Ok(SurfaceFile {
        path: ".kilo/kilo.jsonc",
        key: "mcp",
        format: Format::Jsonc,
    }),
    user: Ok(SurfaceFile {
        path: ".config/kilo/kilo.jsonc",
        key: "mcp",
        format: Format::Jsonc,
    }),
    shares_project_file_with: &[],
    version_requirement: None,
};

pub(super) const HOST: Host = Host {
    registration: &SURFACE,
    capabilities: &[
        (Feature::Stdio, documented!(KILO)),
        (Feature::StdioCwd, IMPLEMENTED),
        (Feature::StdioEnv, documented!(KILO)),
        (Feature::EnvReference, documented!(KILO)),
        (Feature::Http, documented!(KILO)),
        (Feature::HttpHeaders, documented!(KILO)),
        (Feature::NativeOAuth, documented!(KILO_SCHEMA)),
    ],
    schema: Schema {
        stdio: Stdio::Local,
        env: Env::OpenCode,
        http: Http::Remote,
        auth: Auth::Redirect,
    },
    tool_rules: None,
    home: Home::Xdg,
    alternate: Alternate::Custom(existing_file),
    project_note: None,
    #[cfg(feature = "terminal")]
    launch: None,
};

fn existing_file(root: &Path, scope: Scope, mut path: PathBuf) -> crate::Result<(PathBuf, Format)> {
    let candidates = if scope == Scope::Project {
        vec![
            root.join(".kilo/kilo.jsonc"),
            root.join(".kilo/kilo.json"),
            root.join("kilo.jsonc"),
            root.join("kilo.json"),
        ]
    } else {
        vec![path.clone(), path.with_extension("json")]
    };
    let existing: Vec<_> = candidates.into_iter().filter(|p| p.exists()).collect();
    if existing.len() > 1 {
        return Err(Error::invalid(
            "Multiple Kilo project configurations exist; resolve their precedence before setup",
        ));
    }
    if let Some(existing) = existing.into_iter().next() {
        path = existing;
    }
    let format = if path.extension().is_some_and(|ext| ext == "jsonc") {
        Format::Jsonc
    } else {
        Format::Json
    };
    Ok((path, format))
}
