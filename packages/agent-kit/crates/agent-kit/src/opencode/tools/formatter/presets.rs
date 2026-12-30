//! Optional formatter definitions. Resolution and project identity stay with the caller.
use super::Requirement::{self, Air, Biome, Config, Executable, Package, Ruff, Uv};

const WEB: &str = ".js .jsx .mjs .cjs .ts .tsx .mts .cts .html .htm .css .scss .sass .less .vue .svelte .json .jsonc .yaml .yml .toml .xml .md .mdx .graphql .gql";

pub(super) struct Builtin {
    pub(super) name: &'static str,
    pub(super) extensions: &'static str,
    pub(super) arguments: &'static [&'static str],
    pub(super) requirement: Requirement,
}

const fn tool(
    name: &'static str,
    extensions: &'static str,
    arguments: &'static [&'static str],
    requirement: Requirement,
) -> Builtin {
    Builtin {
        name,
        extensions,
        arguments,
        requirement,
    }
}

pub(super) const BUILTINS: &[Builtin] = &[
    tool("gofmt", ".go", &["-w", "$FILE"], Executable),
    tool(
        "mix",
        ".ex .exs .eex .heex .leex .neex .sface",
        &["format", "$FILE"],
        Executable,
    ),
    tool(
        "oxfmt",
        ".js .jsx .mjs .cjs .ts .tsx .mts .cts",
        &["$FILE"],
        Package("oxfmt"),
    ),
    tool("prettier", WEB, &["--write", "$FILE"], Package("prettier")),
    tool("biome", WEB, &["format", "--write", "$FILE"], Biome),
    tool("zig", ".zig .zon", &["fmt", "$FILE"], Executable),
    tool(
        "clang-format",
        ".c .cc .cpp .cxx .c++ .h .hh .hpp .hxx .h++ .ino .C .H",
        &["-i", "$FILE"],
        Config(".clang-format"),
    ),
    tool("ktlint", ".kt .kts", &["-F", "$FILE"], Executable),
    tool("ruff", ".py .pyi", &["format", "$FILE"], Ruff),
    tool("air", ".R", &["format", "$FILE"], Air),
    tool("uv", ".py .pyi", &["format", "--", "$FILE"], Uv),
    tool(
        "rubocop",
        ".rb .rake .gemspec .ru",
        &["--autocorrect", "$FILE"],
        Executable,
    ),
    tool(
        "standardrb",
        ".rb .rake .gemspec .ru",
        &["--fix", "$FILE"],
        Executable,
    ),
    tool("htmlbeautifier", ".erb .html.erb", &["$FILE"], Executable),
    tool("dart", ".dart", &["format", "$FILE"], Executable),
    tool(
        "ocamlformat",
        ".ml .mli",
        &["-i", "$FILE"],
        Config(".ocamlformat"),
    ),
    tool("terraform", ".tf .tfvars", &["fmt", "$FILE"], Executable),
    tool("latexindent", ".tex", &["-w", "-s", "$FILE"], Executable),
    tool("gleam", ".gleam", &["format", "$FILE"], Executable),
    tool("shfmt", ".sh .bash", &["-w", "$FILE"], Executable),
    tool("nixfmt", ".nix", &["$FILE"], Executable),
    tool("rustfmt", ".rs", &["$FILE"], Executable),
    tool("pint", ".php", &["$FILE"], Package("laravel/pint")),
    tool("ormolu", ".hs", &["-i", "$FILE"], Executable),
    tool(
        "cljfmt",
        ".clj .cljs .cljc .edn",
        &["fix", "--quiet", "$FILE"],
        Executable,
    ),
    tool("dfmt", ".d", &["-i", "$FILE"], Executable),
];
