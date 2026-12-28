# Interface languages

The built-in web interface and human CLI output support English (`en`),
Brazilian Portuguese (`pt-BR`), Argentine Spanish (`es-AR`), Simplified
Chinese (`zh-CN`) and Turkish (`tr`). English remains the CLI default. A regional tag selects its
language's one catalog, wherever a language is read: `en-AU` or `en_CA.UTF-8`
gives English, `pt-PT` gives Brazilian Portuguese, every Spanish locale
(`es`, `es-MX`, `es_ES.UTF-8` and so on) gets the `es-AR` catalog, and every
Turkish locale (`tr`, `tr-TR`, `tr-CY`, `tr_TR.UTF-8`) gets the `tr` catalog.

Chinese is the exception, because its regions write two scripts and only
Simplified has a catalog. `zh`, `zh-CN`, `zh-SG`, `zh-MY` and any `zh-Hans` tag
get `zh-CN`. Every other Chinese tag (`zh-TW`, `zh-HK`, `zh-MO`, `zh-Hant` and
so on) is unsupported: `--language` and the config file reject it, and the web
interface moves on to the reader's next language. Browsers add a bare `zh` after
a regional tag, as in `zh-TW,zh;q=0.9,en;q=0.8`, so a `zh` that follows a
Traditional tag is skipped too and that reader gets English. Listing `zh-CN` or
`zh-Hans`, or picking 简体中文 in the selector, still selects Simplified.

```sh
ai-memory --language pt-BR status
ai-memory --language es-AR --help
AI_MEMORY_LANGUAGE=es-AR ai-memory doctor
```

For a persistent terminal preference, set the top-level `language = "pt-BR"`
in `config.toml`. Precedence is `--language`, then `AI_MEMORY_LANGUAGE`, then
the config file, then English. Help and argument-validation errors work before
configuration is loaded, so they use the flag or environment preference.
A `--language` after the harness in `ai-memory run` belongs to that harness,
just like its other native arguments.

The Docker and Podman wrappers pass `AI_MEMORY_LANGUAGE` to the helper
container. You can also put `--language` before a command. For example,
`ai-memory --language pt-BR show` still discovers projects on the host,
and `ai-memory --language es-AR backup --to /tmp/snapshot.tar.gz` writes
the archive to the host path.

The web interface negotiates `Accept-Language` on each request. The language
selector saves an `ai_memory_language` preference cookie scoped to the
installation's URL prefix. It takes precedence over the browser header. Two
operators can use different languages on the same server. HTML responses carry
`Content-Language` and vary by language header and cookie; the JSON API does not.
The one-shot `setup --web` wizard uses the launching CLI's language and passes
it to its setup child.

## Translation boundary

Localize application-owned interface text, accessible labels, human reports,
confirmation questions, help, and explanatory error messages. Keep command
names, flags, identifiers, paths and copied commands intact. Confirmation
prompts accept the same answers in every language: `y`/`yes`, Portuguese
`s`/`sim`, Spanish `s`/`si`/`sí`, Chinese `是`/`是的` and Turkish `e`/`evet`, in any case. A prompt
that must recognize a refusal, such as the `--yolo` warning, also declines
`não`/`nao`, `否`/`不`/`不是`/`不要`/`取消` and `h`/`hayır`/`hayir`/`iptal` next to `n`/`no`, which already
covers Spanish.

Do not translate JSON keys or values, MCP payloads, stored pages, conversation
content, generated agent instructions, generated configuration files, log event
identities, or diagnostic details supplied by an OS, provider or third-party
tool. Those remain usable by automation and retain their original evidence.
Known fixed authentication errors are localized at the display boundary; their
wire representation stays unchanged. Unknown diagnostic text is preserved.
Bundled product guides and release notes keep their source language.

### Generated memory language

The language of generated memory prose is separate from the interface
language. By default, consolidation, dream merges, bootstrap, and
auto-improvement write prose in the dominant language of their input. Set
`[consolidation] output_language` (for example `"English"`) to force one
language for all of them. Evidence quotes, code, identifiers, paths and raw
session history always stay verbatim.

### Known gaps

These strings still appear in English under `pt-BR`, `es-AR`, `zh-CN` and `tr`:

- Text assembled at runtime and passed along by value, so it never reaches the
  catalog as a known template. The `--jail` summary and the web's invalid-URL
  errors, such as `invalid session id`, are examples. The drift test only sees
  format-string literals, so it does not catch this kind of message.
- The description of each accepted value in `--help`, such as the agent list
  under `--agent`. The help catalog covers commands and arguments only.
- Log output (`tracing`), by design.
- The bundled guides in the web documentation pages. They have a Portuguese
  version but no Spanish, Chinese or Turkish one, so `es-AR`, `zh-CN` and `tr` show the English
  text.

## Catalogs and ownership

Fluent resources live under `crates/ai-memory-core/locales/<language>/`:

- `common.ftl`: elapsed times, status labels and fixed protocol errors.
- `cli.ftl`: human command output and interactive prompts.
- `cli-help.ftl`: clap command and argument descriptions.
- `web.ftl`: HTML, progressive enhancement and setup wizard text.
- `diagnostics.ftl`: CLI errors and status lines whose source stays in English,
  plus fixed web labels defined in Rust, such as feature states and guide titles.

Resources are embedded with `include_str!`. Cargo builds the complete binary;
there is no runtime catalog download, JavaScript package or additional build
step. The core `Localizer` owns concurrent Fluent bundles behind `Arc`, so
cloning a context is cheap. Configuration resolves the CLI context once;
web middleware selects a request-local context from router-owned catalogs.
There is no mutable global language.

The English catalog is the reference and the fallback. Keep message IDs stable
when editing wording. Use descriptive names for new messages and named
parameters for values that translators may need to reorder:

```rust
let text = i18n.format("cli-http-server-response", &[
    ("method", method.to_string()),
    ("path", path.to_owned()),
    ("status", status.to_string()),
    ("detail", detail.to_owned()),
]);
```

CLI errors and status lines deep in a command keep their English format string
in the source, where tests and logs rely on it. `Localizer::diagnostic` recognizes
the rendered text at the terminal boundary and returns the translation, keeping
the values it captured. The failure printed when a command exits, and each cause
in its chain, go through it automatically. Text it does not recognize stays as
written, so OS, library and provider details are preserved. Each English value
in `diagnostics.ftl` must equal the source format string. Adding a `bail!`,
`anyhow!`, `.context` or `diagnostic` message means adding it to both catalogs;
the `every_cli_diagnostic_has_a_catalog_entry` test lists anything missing.
A line printed while the command keeps going that interpolates any value (an
error, a warning, a workstream, project or profile name) goes through
`localization::diagnostic(i18n, format!(…))` instead, which translates the same
way and then neutralizes terminal controls; hook warnings get the same from
`process_diagnostic`, and the catalog lines of `run` and the commands that
recover, resume or report its workstreams use `localization::format`, as does
any other catalog line that quotes an error, a reason, or a workspace or
project name (a marker the repository shipped or the server supplies those).
Web templates use `label`, the same lookup, for fixed text that Rust passes to them.
Hook commands run before configuration loads, so they follow only
`AI_MEMORY_LANGUAGE`. Commented configuration snippets printed for pasting stay
in English, like other generated configuration.

Use `message` for typed Fluent values and `count` for numeric plural selectors.
Translate the complete inflected phrase; do not concatenate English suffixes.
`one`, `two` and `three` are positional conveniences for askama, whose pinned
version does not support constructing argument arrays in templates. Their
parameters are `value0`, `value1` and `value2`. Keep a sentence in one message
with its values as parameters; do not assemble it from fragments in a template.

Askama escapes ordinary translated text and substitutions. Never mark a
translation as safe HTML, with one exception: `rich` and `rich_one` escape the
whole message first and then turn its `` `backtick` `` spans into `<code>`, so a
sentence can carry a code token and their output may use the `safe` filter.
Inside a script, use `js`, `js_one`, `js_two`, or `errors_js`: they produce JSON
and escape HTML script delimiters and Unicode line separators. Only these
already-encoded values may use askama's `safe` filter. Progressive enhancement
must use `textContent` for displayed values.

A script finds elements by id, class, role or a `data-*` attribute, never by a
translated attribute such as `aria-label`, `title` or `placeholder`: the
translated value changes with the reader's language, so the selector stops
matching outside English. A test scans every template and script for such
selectors.

## Adding a language or message

Copy all five English resources into a new BCP 47 language directory, translate
them, then register the tag, accepted aliases and embedded resources in
`ai-memory-core::i18n`. Add the language to the browser selector and the
`upgrade` locale checks in `bin/ai-memory` and `bin/ai-memory.ps1`. Preserve the
parameters in each message; use Fluent selectors for the language's plural
forms. Keep technical tokens inside translated prose unchanged. In a language
with double-width characters, pad and truncate terminal columns by display width
(`unicode-width`), never by character count.

A new message belongs in every shipped language in the same change. Help IDs
follow the command/argument path, such as `cli-help-root-status-json-help`.
The CLI metadata test compares the reference catalog with clap, so editing a
help description or adding a flag also requires updating its catalog entries.
The resources are ordinary UTF-8 text; contributors can edit them directly.

## Validation

Run the repository's normal formatting, clippy, test and dependency gates.
Focused checks during translation work are:

```sh
cargo test -p ai-memory-core i18n::tests
cargo test -p ai-memory-cli --lib localization::tests
cargo test -p ai-memory-web localization --all-features
```

Tests validate Fluent syntax, duplicate IDs, language parity, parameter parity,
CLI help drift, CLI diagnostic coverage, language negotiation and isolation,
script escaping, selectors that do not depend on translated text, unchanged
API responses, and the administrative gate with Portuguese HTML. When changing
browser messages, inspect rendered pages in every language and check keyboard
navigation, labels, long text and the small-screen layout.
