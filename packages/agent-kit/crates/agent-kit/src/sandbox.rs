//! OS write guards. The host selects policy, validates filesystem ownership
//! and supplies resolved roots. File reads are unrestricted unless the
//! application requests additional macOS read restrictions.
use crate::{Error, Result};
use std::{
    fmt::Write,
    path::{Path, PathBuf},
    process::Command,
};

/// The selected paths are already resolved by the application.
#[derive(Clone, Copy)]
pub enum Writable<'a> {
    Tree(&'a Path),
    /// Includes sibling names beginning with the last component.
    Prefix(&'a Path),
    Exact(&'a Path),
}

/// Allow only these outbound connections. An empty set denies all outbound
/// connects. This does not restrict listeners.
#[derive(Default)]
pub struct Outbound<'a> {
    pub loopback: &'a [u16],
    pub socket_trees: &'a [PathBuf],
    pub sockets: &'a [&'a str],
}

/// A macOS write guard. Outbound traffic is unchanged unless explicitly
/// restricted. No programs or device nodes are exempt by default.
#[derive(Default)]
pub struct Seatbelt<'a> {
    pub writable: Vec<Writable<'a>>,
    pub outbound: Option<Outbound<'a>>,
    pub deny_services: &'a [&'a str],
    pub tag: Option<&'a str>,
    /// Include the standard descriptors and terminal device paths.
    pub terminal: bool,
}

fn invalid() -> Error {
    Error::invalid("Invalid sandbox path, service, tag or port")
}

fn path_text(path: &Path) -> Result<&str> {
    let path = path.to_str().ok_or_else(invalid)?;
    if !path.starts_with('/')
        || path.split('/').any(|p| p == "..")
        || path.chars().any(char::is_control)
    {
        return Err(invalid());
    }
    Ok(path)
}

fn quoted(text: &str) -> Result<String> {
    if text.is_empty() || text.chars().any(char::is_control) {
        return Err(invalid());
    }
    Ok(format!(
        "\"{}\"",
        text.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

fn rule(entry: Writable<'_>) -> Result<String> {
    Ok(match entry {
        Writable::Tree(path) => format!("(subpath {})", quoted(path_text(path)?)?),
        Writable::Exact(path) => format!("(literal {})", quoted(path_text(path)?)?),
        Writable::Prefix(path) => {
            let text = path_text(path)?;
            if path.file_name().is_none() {
                return Err(invalid());
            }
            let mut escaped = String::new();
            for c in text.chars() {
                if "\\.+*?()|[]{}^$\"".contains(c) {
                    escaped.push('\\');
                }
                escaped.push(c);
            }
            format!("(regex #\"^{escaped}\")")
        }
    })
}

impl Seatbelt<'_> {
    /// Render a profile for an application helper that applies it before exec.
    ///
    /// # Errors
    /// Refuses relative, unrepresentable or ambiguous paths and invalid ports.
    pub fn profile(&self) -> Result<String> {
        let tag = self
            .tag
            .map(quoted)
            .transpose()?
            .map_or_else(String::new, |s| format!(" (with message {s})"));
        let mut profile = format!("(version 1)\n(allow default)\n(deny file-write*{tag})\n");
        if !self.writable.is_empty() || self.terminal {
            profile.push_str("(allow file-write*");
            for entry in &self.writable {
                let _ = write!(profile, "\n  {}", rule(*entry)?);
            }
            if self.terminal {
                profile.push_str(" (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/tty\") (literal \"/dev/ptmx\") (literal \"/dev/dtracehelper\") (regex #\"^/dev/ttys[0-9]+$\") (regex #\"^/dev/fd/[0-9]+$\")");
            }
            profile.push_str(")\n");
        }
        for name in self.deny_services {
            let _ = writeln!(
                profile,
                "(deny mach-lookup (global-name {}){tag})",
                quoted(name)?
            );
        }
        if let Some(access) = &self.outbound {
            let _ = writeln!(profile, "(deny network-outbound{tag})");
            let mut allow = String::new();
            for port in access.loopback {
                if *port == 0 {
                    return Err(invalid());
                }
                let _ = write!(allow, " (remote ip \"localhost:{port}\")");
            }
            for path in access.socket_trees {
                let _ = write!(
                    allow,
                    " (remote unix-socket {})",
                    rule(Writable::Tree(path))?
                );
            }
            for path in access.sockets {
                let _ = write!(
                    allow,
                    " (remote unix-socket (path-literal {}))",
                    quoted(path_text(Path::new(path))?)?
                );
            }
            if !allow.is_empty() {
                let _ = writeln!(profile, "(allow network-outbound{allow})");
            }
        }
        Ok(profile)
    }

    /// Deny filesystem reads inside selected trees with optional exceptions
    /// for individual resolved files. A host can, for example, exclude a home
    /// directory while permitting a trusted executable installed there.
    /// This does not revoke inherited descriptors or restrict other services.
    ///
    /// # Errors
    /// Rejects relative or ambiguous paths and exceptions outside the trees.
    pub fn profile_hiding(&self, trees: &[&Path], files: &[&Path]) -> Result<String> {
        let mut profile = self.profile()?;
        for tree in trees {
            let _ = writeln!(profile, "(deny file-read* {})", rule(Writable::Tree(tree))?);
        }
        for file in files {
            if file.file_name().is_none()
                || !trees
                    .iter()
                    .any(|root| file.starts_with(root) && file != root)
            {
                return Err(invalid());
            }
            let _ = writeln!(
                profile,
                "(allow file-read* {})",
                rule(Writable::Exact(file))?
            );
        }
        Ok(profile)
    }

    /// Prepare a confined child. Set cwd and a reviewed environment on the
    /// returned command. No fallback to an unconstrained program.
    ///
    /// # Errors
    /// Refuses unsupported platforms, invalid profiles and relative programs.
    pub fn command(&self, program: &Path) -> Result<Command> {
        self.command_hiding(program, &[], &[])
    }

    /// Launch with the additional read rules from [`Self::profile_hiding`].
    /// Supply resolved absolute paths, including the program. Set a reviewed
    /// working directory and environment before spawn.
    ///
    /// # Errors
    /// Refuses unsupported platforms, invalid profiles and relative programs.
    pub fn command_hiding(
        &self,
        program: &Path,
        trees: &[&Path],
        files: &[&Path],
    ) -> Result<Command> {
        if !cfg!(target_os = "macos") {
            return Err(Error::invalid("Seatbelt requires macOS"));
        }
        path_text(program)?;
        let mut command = Command::new("/usr/bin/sandbox-exec");
        command
            .arg("-p")
            .arg(self.profile_hiding(trees, files)?)
            .arg("--")
            .arg(program)
            .env_clear();
        Ok(command)
    }
}

/// Linux bubblewrap write guard, using a read-only root and explicit bind
/// mounts. A separate network namespace is optional. Supply the trusted
/// bubblewrap executable separately. Append the reviewed program and argv.
///
/// # Errors
/// Rejects relative, non-UTF-8 and traversing mount paths.
pub fn bubblewrap(writable: &[PathBuf], private_network: bool) -> Result<Vec<String>> {
    let mut args = [
        "--ro-bind",
        "/",
        "/",
        "--dev-bind",
        "/dev",
        "/dev",
        "--proc",
        "/proc",
        "--die-with-parent",
    ]
    .map(String::from)
    .to_vec();
    if private_network {
        args.push("--unshare-net".into());
    }
    for path in writable {
        let text = path_text(path)?;
        args.extend(["--bind".into(), text.into(), text.into()]);
    }
    args.push("--".into());
    Ok(args)
}
