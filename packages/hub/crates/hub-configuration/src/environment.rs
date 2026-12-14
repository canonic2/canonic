/// Platform keys every generation captures from the requesting client.
pub const BASELINE: &[&str] = &[
    "PATH",
    "HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
    "LANG",
    "LC_ALL",
    "USER",
    "SHELL",
    "SDKROOT",
    "DEVELOPER_DIR",
];

/// Terminal capabilities and color preferences, captured only for exec and
/// shell plans. Target nodes, named commands included, omit them: they would
/// enter fingerprints and stop callers with different terminals from sharing
/// a generation.
pub const TERMINAL: &[&str] = &[
    "TERM",
    "COLORTERM",
    "TERM_PROGRAM",
    "TERM_PROGRAM_VERSION",
    "NO_COLOR",
    "FORCE_COLOR",
    "CLICOLOR",
    "CLICOLOR_FORCE",
];
