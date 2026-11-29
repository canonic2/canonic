//! Bounded project configuration reads and explicit, non-overwriting
//! starter-file creation.

use super::{Configuration, Error, MAX_BYTES, location::select};
use crate::workspaces::storage::sync;
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

const BASE: &str = "# Shared Hub project configuration. Add services and commands for your project.\nversion: 2\ncheckout:\n  provider: git\nservices: {}\ncommands: {}\n";
const LOCAL: &str = "# Local overrides; do not commit this file.\nversion: 2\nenv: {}\n";

fn root(path: &Path) -> Result<PathBuf, Error> {
    let path = path.canonicalize().map_err(|error| {
        Error::new(
            "project",
            "/",
            format!("cannot resolve project directory: {error}"),
        )
    })?;
    if !path.is_dir() {
        return Err(Error::new(
            "project",
            "/",
            "project root must be a directory",
        ));
    }
    Ok(path)
}

pub(crate) fn read(path: &Path) -> Result<Option<String>, Error> {
    let file = path.file_name().unwrap_or_default().to_string_lossy();
    read_labeled(path, &file)
}

fn read_labeled(path: &Path, file: &str) -> Result<Option<String>, Error> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(Error::new(
                file,
                "/",
                format!("cannot inspect file: {error}"),
            ));
        }
    };
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(Error::new(
            file,
            "/",
            "expected a regular file, not a symlink or directory",
        ));
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take((MAX_BYTES + 1) as u64).read_to_end(&mut bytes))
        .map_err(|error| Error::new(file, "/", format!("cannot read file: {error}")))?;
    if bytes.len() > MAX_BYTES {
        return Err(Error::new(file, "/", "file exceeds 1 MiB"));
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| Error::new(file, "/", "file must be UTF-8"))
}

/// The checkout's configuration at its default location.
pub(crate) fn load(
    path: &Path,
    overrides: &BTreeMap<String, String>,
) -> Result<Configuration, Error> {
    load_at(path, None, overrides)
}

/// The checkout's configuration from `config` when given (`--config`), else
/// from its default location. A selected file that is missing or invalid
/// refuses; no other location is tried.
pub(crate) fn load_at(
    path: &Path,
    config: Option<&Path>,
    overrides: &BTreeMap<String, String>,
) -> Result<Configuration, Error> {
    let _traced = crate::interface::trace::span("config.load");
    let root = root(path)?;
    let location = select(&root, config)?.ok_or_else(|| {
        Error::new(
            "hub.yml",
            "/",
            "hub.yml is missing; run hub init, add .config/hub.yml or select --config",
        )
    })?;
    let base = read_labeled(&location.base, &location.base_label)?.ok_or_else(|| {
        Error::new(
            &location.base_label,
            "/",
            "the configuration file is missing",
        )
    })?;
    let local = read_labeled(&location.local, &location.local_label)?;
    let relabel = |file: &str| match file {
        "hub.yml" => location.base_label.clone(),
        "hub.local.yml" => location.local_label.clone(),
        other => other.to_owned(),
    };
    let mut config =
        Configuration::parse(&base, local.as_deref(), overrides).map_err(|mut error| {
            error.source_file = relabel(&error.source_file);
            error
        })?;
    if config.recipe.hooks.allow_commands {
        let approved = location.local.canonicalize().ok().as_ref() == Some(&location.local)
            && location
                .local
                .strip_prefix(&root)
                .ok()
                .and_then(Path::to_str)
                .is_some_and(|path| crate::execution::secrets::ignored_project_path(&root, path));
        if !approved {
            return Err(Error::new(
                &location.local_label,
                "/hooks/allow_commands",
                "command hook approval requires an ignored, untracked, non-symlink local file inside this checkout",
            ));
        }
    }
    for input in &mut config.inputs {
        input.file = relabel(&input.file);
    }
    for source in config.provenance.values_mut() {
        *source = relabel(source);
    }
    config.location = Some(location);
    Ok(config)
}

/// The pair a starter belongs to: the selected, valid configuration for its
/// local file, else the `--config` file or root `hub.yml` for a new base,
/// which refuses when either default location already has one.
fn starter_location(
    root: &Path,
    config: Option<&Path>,
    local: bool,
) -> Result<super::location::Location, Error> {
    if local {
        return Ok(load_at(root, config, &BTreeMap::new())?
            .location
            .expect("loaded configuration has a location"));
    }
    if let (None, Some(existing)) = (config, select(root, None)?) {
        return Err(Error::new(
            &existing.base_label,
            "/",
            "file already exists; refusing to overwrite",
        ));
    }
    let path = config.map_or_else(
        || root.join("hub.yml"),
        |path| super::location::absolute(path, root),
    );
    Ok(super::location::Location::for_base(root, path))
}

/// Create the starter `hub.yml`, or with `local` its `hub.local.yml`. Without
/// `config` the base goes to the checkout root and is refused when either
/// default location already has one; `--config` chooses the base. The local
/// file is the selected base's sibling and is ignored beside it.
pub(crate) fn initialize(
    path: &Path,
    config: Option<&Path>,
    local: bool,
    provider: Option<&str>,
) -> Result<Vec<String>, Error> {
    let root = root(path)?;
    let base = BASE.replace(
        "provider: git",
        &format!("provider: {}", provider.unwrap_or("git")),
    );
    let location = starter_location(&root, config, local)?;
    let (target, name, content) = if local {
        (&location.local, location.local_label.as_str(), LOCAL)
    } else {
        (&location.base, location.base_label.as_str(), base.as_str())
    };
    if fs::symlink_metadata(target).is_ok() {
        return Err(Error::new(
            name,
            "/",
            "file already exists; refusing to overwrite",
        ));
    }
    let folder = target.parent().unwrap_or(&root);
    if !local {
        fs::create_dir_all(folder)
            .map_err(|error| Error::new(name, "/", format!("cannot create its folder: {error}")))?;
    }
    let ignore_label = Path::new(&location.local_label)
        .with_file_name(".gitignore")
        .to_string_lossy()
        .into_owned();
    let ignore_path = folder.join(".gitignore");
    let ignore = read(&ignore_path)?.unwrap_or_default();
    let append = !ignore.lines().any(|line| line == "/hub.local.yml");
    if append
        && ignore.len() + "/hub.local.yml\n".len() + usize::from(!ignore.ends_with('\n'))
            > MAX_BYTES
    {
        return Err(Error::new(
            &ignore_label,
            "/",
            "ignore update would exceed 1 MiB",
        ));
    }
    // Open the ignore file before creating hub.yml, so ordinary permission
    // failures cannot leave a configuration whose local overlay would be tracked.
    let mut ignore_file = if append {
        Some(
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&ignore_path)
                .map_err(|error| {
                    Error::new(
                        &ignore_label,
                        "/",
                        format!("cannot update ignore file: {error}"),
                    )
                })?,
        )
    } else {
        None
    };
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)
        .map_err(|error| Error::new(name, "/", format!("cannot create starter: {error}")))?;
    file.write_all(content.as_bytes())
        .and_then(|()| sync(&file))
        .map_err(|error| {
            Error::new(
                name,
                "/",
                format!("cannot finish starter file: {error}; inspect the partial file"),
            )
        })?;
    let mut written = vec![name.into()];
    if let Some(file) = &mut ignore_file {
        let suffix = if ignore.is_empty() || ignore.ends_with('\n') {
            "/hub.local.yml\n"
        } else {
            "\n/hub.local.yml\n"
        };
        file.write_all(suffix.as_bytes())
            .and_then(|()| sync(file))
            .map_err(|error| {
                Error::new(
                    &ignore_label,
                    "/",
                    format!("cannot finish ignore update: {error}; starter file was retained"),
                )
            })?;
        written.push(ignore_label);
    }
    Ok(written)
}
