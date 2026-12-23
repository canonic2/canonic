//! Filesystem I/O adapter for agent asset analysis: bounded discovery, bounded file reading,
//! symlink/collision/incomplete-scan recording, and local link target resolution.

mod layout;
use layout::{Mode, classify, is_native_entry, next_dir_mode};

use super::{Asset, AssetKind, Content, gitignore};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Read,
    path::{Component, Path, PathBuf},
};
use unicode_normalization::UnicodeNormalization;

const MAX_DEPTH: usize = 12;
const MAX_FILES: usize = 10_000;
/// Maximum bytes read from a single file (1 MiB).
pub(crate) const MAX_FILE_BYTES: u64 = 1_048_576;
/// Maximum total bytes read across all discovered files in one lint run (16 MiB).
const MAX_TOTAL_BYTES: u64 = 16_777_216;

/// A symlink encountered inside a scanned asset tree.
#[derive(Clone, Debug)]
pub(crate) struct Symlink {
    pub(crate) display_path: String,
    pub(crate) target: Option<PathBuf>,
    pub(crate) broken: bool,
    pub(crate) escapes_root: bool,
}

/// Two sibling entries that collide under case-folding + Unicode NFC normalization.
#[derive(Clone, Debug)]
pub(crate) struct SiblingCollision {
    pub(crate) display_path: String,
    pub(crate) other_path: String,
}

/// An incomplete-scan error recorded during traversal so truncated runs never pass silently.
#[derive(Clone, Debug)]
pub(crate) struct ScanIssue {
    pub(crate) display_path: String,
    pub(crate) code: &'static str,
    pub(crate) message: String,
}

/// Outcome of reading an `@[label](path)` include target within the byte budget.
pub(crate) enum IncludeText {
    NotRequested,
    Text(String),
    TooLarge(u64),
    Unreadable,
}

/// Outcome of resolving a local link or `@[label](path)` include on disk.
pub(crate) enum ResolvedTarget {
    Found {
        canonical: PathBuf,
        display: String,
        is_file: bool,
        text: IncludeText,
    },
    EscapesRoot,
    Missing,
}

/// Everything the filesystem adapter captured in one scan.
pub(crate) struct Scan {
    pub(crate) canonical_root: PathBuf,
    pub(crate) assets: Vec<Asset>,
    pub(crate) symlinks: Vec<Symlink>,
    pub(crate) collisions: Vec<SiblingCollision>,
    pub(crate) issues: Vec<ScanIssue>,
    pub(crate) truncated: bool,
}

impl Scan {
    /// Resolve a local Markdown link or `@[label](path)` target relative to `from_file`.
    /// Reads the target file into memory (bounded by `MAX_FILE_BYTES`) only when `read_text` is true.
    pub(crate) fn resolve_target(
        &self,
        from_file: &Path,
        target: &str,
        read_text: bool,
    ) -> ResolvedTarget {
        let Some(file_dir) = from_file.parent() else {
            return ResolvedTarget::Missing;
        };
        let candidate = if target.starts_with('/') {
            self.canonical_root.join(target.trim_start_matches('/'))
        } else {
            file_dir.join(target)
        };
        if let Some(found) = self.probe_existing(&candidate, read_text) {
            return found;
        }
        // Guides and skills often link to project-root-relative paths without `./` or `../`.
        if !target.starts_with("./")
            && !target.starts_with("../")
            && !target.starts_with('/')
            && let Some(found) = self.probe_existing(&self.canonical_root.join(target), read_text)
        {
            return found;
        }
        let normalized = normalize_lexical(&candidate);
        if normalized.starts_with(&self.canonical_root) {
            ResolvedTarget::Missing
        } else {
            ResolvedTarget::EscapesRoot
        }
    }

    fn probe_existing(&self, path: &Path, read_text: bool) -> Option<ResolvedTarget> {
        // Require `canonicalize` to succeed so dangling symlinks resolve as Missing (broken_link/broken_include)
        // rather than silently passing as Found.
        let canonical = fs::canonicalize(path).ok()?;
        if !canonical.starts_with(&self.canonical_root) {
            return Some(ResolvedTarget::EscapesRoot);
        }
        let meta = fs::metadata(&canonical).ok()?;
        let is_file = meta.is_file();
        let display = display_rel(&self.canonical_root, &canonical);
        let text = if read_text && is_file {
            read_include_text(&canonical, meta.len())
        } else {
            IncludeText::NotRequested
        };
        Some(ResolvedTarget::Found {
            canonical,
            display,
            is_file,
            text,
        })
    }
}

/// Scan `project_root` (native project layout when `explicit_paths` is empty,
/// or only the requested `explicit_paths` otherwise).
pub(crate) fn scan(project_root: &Path, explicit_paths: &[PathBuf]) -> Result<Scan, String> {
    if !project_root.exists() {
        return Err(format!(
            "project directory does not exist: {}",
            project_root.display()
        ));
    }
    // Canonicalize upfront so relative roots (`.`) and macOS `/var` -> `/private/var`
    // symlinks never mismatch during root-boundary or ancestor-chain checks.
    let canonical_root = fs::canonicalize(project_root)
        .map_err(|err| format!("cannot resolve project directory: {err}"))?;
    let mut walker = Walker {
        canonical_root: canonical_root.clone(),
        seen_files: BTreeSet::new(),
        ignores: gitignore::IgnoreStack::default(),
        bytes_read: 0,
        assets: Vec::new(),
        symlinks: Vec::new(),
        collisions: Vec::new(),
        issues: Vec::new(),
        truncated: false,
        file_limit_reported: false,
        read_budget_reported: false,
    };

    if explicit_paths.is_empty() {
        walker.walk(&canonical_root, Mode::Native, 0);
    } else {
        for raw in explicit_paths {
            walker.visit_explicit(raw)?;
        }
    }

    walker
        .assets
        .sort_by(|a, b| a.display_path.cmp(&b.display_path));
    walker
        .symlinks
        .sort_by(|a, b| a.display_path.cmp(&b.display_path));
    walker
        .collisions
        .sort_by(|a, b| a.display_path.cmp(&b.display_path));
    walker
        .issues
        .sort_by(|a, b| a.display_path.cmp(&b.display_path).then(a.code.cmp(b.code)));

    Ok(Scan {
        canonical_root,
        assets: walker.assets,
        symlinks: walker.symlinks,
        collisions: walker.collisions,
        issues: walker.issues,
        truncated: walker.truncated,
    })
}

struct Walker {
    canonical_root: PathBuf,
    seen_files: BTreeSet<PathBuf>,
    ignores: gitignore::IgnoreStack,
    bytes_read: u64,
    assets: Vec<Asset>,
    symlinks: Vec<Symlink>,
    collisions: Vec<SiblingCollision>,
    issues: Vec<ScanIssue>,
    truncated: bool,
    file_limit_reported: bool,
    read_budget_reported: bool,
}

impl Walker {
    /// Validate an explicit `--path` stays inside `canonical_root` (rejecting absolute paths,
    /// `../` escapes, trailing-slash symlink bypasses, and intermediate symlinks leaving the root).
    fn visit_explicit(&mut self, raw: &Path) -> Result<(), String> {
        let stripped = strip_trailing_separators(raw);
        let joined = if stripped.is_absolute() {
            stripped
        } else {
            self.canonical_root.join(&stripped)
        };
        let lexical = normalize_lexical(&joined);
        if !lexical.starts_with(&self.canonical_root) {
            return Err(format!(
                "lint path '{}' must stay within the project root",
                raw.display()
            ));
        }

        // Check every intermediate component and the leaf itself for symlinks before following.
        if let Some(symlink_path) = first_symlink_component(&self.canonical_root, &lexical) {
            let resolved = fs::canonicalize(&symlink_path).ok();
            if resolved
                .as_ref()
                .is_some_and(|canon| !canon.starts_with(&self.canonical_root))
            {
                return Err(format!(
                    "lint path '{}' escapes the project root through symlink '{}'",
                    raw.display(),
                    self.display(&symlink_path)
                ));
            }
            self.record_symlink(&symlink_path);
            return Ok(());
        }

        let Ok(meta) = fs::symlink_metadata(&lexical) else {
            return Err(format!("lint path does not exist: {}", raw.display()));
        };
        let canonical = fs::canonicalize(&lexical)
            .map_err(|err| format!("cannot resolve lint path '{}': {err}", raw.display()))?;
        if !canonical.starts_with(&self.canonical_root) {
            return Err(format!(
                "lint path '{}' must stay within the project root",
                raw.display()
            ));
        }
        if meta.is_file() {
            self.visit_file(
                &canonical,
                Mode::Explicit {
                    direct_fallback: true,
                    single_file: true,
                },
            );
        } else if meta.is_dir() {
            let direct_fallback = !canonical.join("rules").is_dir()
                && !canonical.join("skills").is_dir()
                && !canonical.join("guides").is_dir();
            self.walk(
                &canonical,
                Mode::Explicit {
                    direct_fallback,
                    single_file: false,
                },
                0,
            );
        }
        Ok(())
    }

    fn walk(&mut self, dir: &Path, mode: Mode, depth: usize) {
        if depth > MAX_DEPTH {
            self.truncated = true;
            self.issues.push(ScanIssue {
                display_path: self.display(dir),
                code: "scan_depth_limit",
                message: format!(
                    "directory exceeds maximum scan depth ({MAX_DEPTH}); scan is incomplete"
                ),
            });
            return;
        }
        if self.assets.len() >= MAX_FILES {
            self.record_file_limit();
            return;
        }
        let Ok(read_dir) = fs::read_dir(dir) else {
            self.truncated = true;
            self.issues.push(ScanIssue {
                display_path: self.display(dir),
                code: "scan_unreadable_dir",
                message: "directory could not be read; scan is incomplete".to_owned(),
            });
            return;
        };
        let mut entries: Vec<(String, PathBuf, fs::FileType)> = Vec::new();
        for item in read_dir {
            if let Ok(entry) = item {
                if let Ok(ft) = entry.file_type() {
                    entries.push((
                        entry.file_name().to_string_lossy().into_owned(),
                        entry.path(),
                        ft,
                    ));
                }
            } else {
                self.truncated = true;
                self.issues.push(ScanIssue {
                    display_path: self.display(dir),
                    code: "scan_unreadable_dir",
                    message: "directory entry could not be read; scan is incomplete".to_owned(),
                });
            }
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));

        if !matches!(mode, Mode::Native) {
            self.record_sibling_collisions(dir, &entries);
        }

        // Load cascading `.gitignore` rules for native directory pruning while never
        // hiding recognized agent roots (`.agents`, `.claude`, `.codex`, etc.) or instruction files.
        let pushed_ignore = matches!(mode, Mode::Native)
            && gitignore::read_dir_gitignore(dir)
                .is_some_and(|text| self.ignores.push(&self.display(dir), &text));

        for (name, path, ft) in entries {
            if name == ".DS_Store" {
                continue;
            }
            if ft.is_symlink() {
                if !matches!(mode, Mode::Native) || is_native_entry(&name) {
                    self.record_symlink(&path);
                }
                continue;
            }
            if ft.is_file() {
                self.visit_file(&path, mode);
                continue;
            }
            if !ft.is_dir() {
                continue;
            }
            if let Some(next_mode) = next_dir_mode(&name, dir, mode, depth) {
                // Only prune ordinary non-agent directories via `.gitignore`; recognized native
                // agent roots transition to `Mode::AssetSubtree` and are always inspected.
                if matches!(mode, Mode::Native)
                    && matches!(next_mode, Mode::Native)
                    && self.ignores.is_dir_ignored(&self.display(&path))
                {
                    continue;
                }
                self.walk(&path, next_mode, depth + 1);
            }
        }

        if pushed_ignore {
            self.ignores.pop();
        }
    }

    fn visit_file(&mut self, path: &Path, mode: Mode) {
        if self.assets.len() >= MAX_FILES {
            self.record_file_limit();
            return;
        }
        let display_path = self.display(path);
        let Some((kind, scope_root, bundle_rel_path, host_hint)) =
            classify(&display_path, path, mode, &self.canonical_root)
        else {
            return;
        };
        let key = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if !self.seen_files.insert(key) {
            return;
        }
        let content = if kind == AssetKind::BundleFile {
            Content::BinarySkipped
        } else {
            self.read_asset_content(path)
        };
        self.assets.push(Asset {
            abs_path: path.to_path_buf(),
            display_path,
            bundle_rel_path,
            kind,
            scope_root,
            host_hint,
            from_explicit_path: matches!(mode, Mode::Explicit { .. }),
            content,
        });
    }

    fn read_asset_content(&mut self, path: &Path) -> Content {
        if self.bytes_read >= MAX_TOTAL_BYTES {
            self.record_read_budget();
            return Content::Unreadable;
        }
        let remaining = MAX_TOTAL_BYTES - self.bytes_read;
        let limit = MAX_FILE_BYTES.min(remaining);
        match read_bounded_bytes(path, limit) {
            Ok(BoundedRead::Bytes(bytes)) => {
                self.bytes_read = self.bytes_read.saturating_add(bytes.len() as u64);
                match String::from_utf8(bytes) {
                    Ok(text) if text.trim().is_empty() => Content::Empty,
                    Ok(text) => Content::Text(text),
                    Err(_) => Content::InvalidUtf8,
                }
            }
            Ok(BoundedRead::ExceedsLimit(actual)) => {
                if actual <= MAX_FILE_BYTES {
                    // Exceeded remaining aggregate read budget rather than single-file cap.
                    self.bytes_read = MAX_TOTAL_BYTES;
                    self.record_read_budget();
                    Content::Unreadable
                } else {
                    Content::TooLarge { bytes: actual }
                }
            }
            Err(_) => Content::Unreadable,
        }
    }

    fn record_file_limit(&mut self) {
        self.truncated = true;
        if !self.file_limit_reported {
            self.file_limit_reported = true;
            self.issues.push(ScanIssue {
                display_path: ".".to_owned(),
                code: "scan_file_limit",
                message: format!(
                    "discovery reached the {MAX_FILES}-file cap; narrow scope with --path"
                ),
            });
        }
    }

    fn record_read_budget(&mut self) {
        self.truncated = true;
        if !self.read_budget_reported {
            self.read_budget_reported = true;
            self.issues.push(ScanIssue {
                display_path: ".".to_owned(),
                code: "scan_read_budget",
                message: format!(
                    "lint reached the {MAX_TOTAL_BYTES}-byte total read cap; narrow scope with --path"
                ),
            });
        }
    }

    fn record_symlink(&mut self, abs_path: &Path) {
        let target = fs::read_link(abs_path).ok();
        let resolved = fs::canonicalize(abs_path).ok();
        self.symlinks.push(Symlink {
            display_path: self.display(abs_path),
            target,
            broken: resolved.is_none(),
            escapes_root: resolved
                .as_ref()
                .is_some_and(|canon| !canon.starts_with(&self.canonical_root)),
        });
    }

    fn record_sibling_collisions(
        &mut self,
        dir: &Path,
        entries: &[(String, PathBuf, fs::FileType)],
    ) {
        let mut by_key: BTreeMap<String, &str> = BTreeMap::new();
        for (name, path, _) in entries {
            let key = fold_key(name);
            if let Some(&prev) = by_key.get(&key) {
                if prev != name {
                    self.collisions.push(SiblingCollision {
                        display_path: self.display(path),
                        other_path: self.display(&dir.join(prev)),
                    });
                }
            } else {
                by_key.insert(key, name.as_str());
            }
        }
    }

    fn display(&self, path: &Path) -> String {
        display_rel(&self.canonical_root, path)
    }
}

enum BoundedRead {
    Bytes(Vec<u8>),
    ExceedsLimit(u64),
}

fn read_bounded_bytes(path: &Path, max_bytes: u64) -> std::io::Result<BoundedRead> {
    let file = File::open(path)?;
    let meta = file.metadata()?;
    if meta.len() > max_bytes {
        return Ok(BoundedRead::ExceedsLimit(meta.len()));
    }
    let mut buf = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    file.take(max_bytes + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > max_bytes {
        Ok(BoundedRead::ExceedsLimit(buf.len() as u64))
    } else {
        Ok(BoundedRead::Bytes(buf))
    }
}

fn read_include_text(path: &Path, meta_len: u64) -> IncludeText {
    if meta_len > MAX_FILE_BYTES {
        return IncludeText::TooLarge(meta_len);
    }
    match read_bounded_bytes(path, MAX_FILE_BYTES) {
        Ok(BoundedRead::Bytes(bytes)) => match String::from_utf8(bytes) {
            Ok(text) => IncludeText::Text(text),
            Err(_) => IncludeText::Unreadable,
        },
        Ok(BoundedRead::ExceedsLimit(bytes)) => IncludeText::TooLarge(bytes),
        Err(_) => IncludeText::Unreadable,
    }
}

fn strip_trailing_separators(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        out.push(component.as_os_str());
    }
    out
}

/// Return the first symlink component between `canonical_root` and `target` (inclusive), if any.
fn first_symlink_component(canonical_root: &Path, target: &Path) -> Option<PathBuf> {
    let rel = target.strip_prefix(canonical_root).ok()?;
    let mut current = canonical_root.to_path_buf();
    for component in rel.components() {
        current.push(component.as_os_str());
        if let Ok(meta) = fs::symlink_metadata(&current)
            && meta.file_type().is_symlink()
        {
            return Some(current);
        }
    }
    None
}

pub(crate) fn display_rel(canonical_root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(canonical_root).unwrap_or(path);
    let rendered = normalize_path(rel);
    if rendered.is_empty() {
        ".".to_owned()
    } else {
        rendered
    }
}

#[must_use]
pub fn normalize_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

pub(crate) fn fold_key(value: &str) -> String {
    value
        .nfc()
        .flat_map(char::to_uppercase)
        .collect::<String>()
        .nfc()
        .collect()
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(component.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}
