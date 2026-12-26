# Extensions

Phase 1 extensions are **data-only**: a manifest plus data files, never code that
runs in the app. An extension may also declare `contributes.languageServers` to
name an external LSP server program (plus pinned download/package metadata);
Baton only downloads or installs that program after the user explicitly clicks
install. This folder is the registry — serve it from a static host (the default
registry is this folder on GitHub raw URLs).

## Layout

```
extensions/
  index.json              generated registry index (do not edit by hand)
  README.md
  <id>/extension.json     manifest (folder name must equal the manifest id)
  <id>/<other files>      e.g. simple-mode grammars; listed in index.json with sha256
```

## Manifest

`extension.json` is an `ExtensionManifest`:

| Field | Meaning |
| --- | --- |
| `id` | Unique id, `[a-z0-9-]+`, also the install folder name. |
| `name` | Display name. |
| `version` | Semver `x.y.z`. |
| `description` | Short description; Korean for language servers, English for the older kinds. |
| `publisher` | Publisher id, e.g. `baton`. |
| `baton` | Optional minimum Baton version. |
| `license` | SPDX id of the original work's license, e.g. `MIT`. |
| `author` | Original author or project credited. |
| `homepage` | Project page of the original work. |
| `contributes` | Map of contribution kinds; `languages`, `themes`, and `languageServers`. |

A language needs `id`, `name`, optional `extensions` (`.go`), `filenames`
(`Dockerfile`), `comments` (`line`, `block`), `indentUnit`, and a `grammar`:

- `{ "legacyMode": { "mode": "go" } }` — a mode bundled with Baton from
  `@codemirror/legacy-modes` (`mode` is the module under `mode/`; add `export`
  when the exported name differs, e.g. `{ "mode": "clike", "export": "kotlin" }`).
- `{ "simpleMode": "dotenv.json" }` — a JSON file in the extension folder in
  CodeMirror simple-mode form: `states.start` is required, regexes are strings,
  only the `i` flag is allowed.

## Themes

A theme extension contributes `contributes.themes`, an array of themes:

| Field | Meaning |
| --- | --- |
| `id` | `[a-z0-9-]+`, unique within the extension, e.g. `mocha`. |
| `name` | Display name, e.g. `Catppuccin Mocha`. |
| `type` | `light` or `dark`; missing colors fall back to Baton's built-in theme of that type. |
| `colors` | Required object; keys are `THEME_COLOR_KEYS` (`bg`, `surface`, `text`, `accent`, …) in `src/extensions/api.ts`. |
| `syntax` | Optional `THEME_SYNTAX_KEYS` (`keyword`, `string`, `comment`, …). |
| `terminal` | Optional `THEME_TERMINAL_KEYS`: the 16 ANSI colors plus `background`, `foreground`, `cursor`, `selection`. |

Values must be `#rrggbb`, `#rrggbbaa` or `rgb(r g b / NN%)`
(space-separated RGB, optional percentage alpha). Use `rgb(... / 6%)` for
`hover` and `rgb(... / 14%)` for soft tokens such as `accent-soft`.

Credit the palette's original project with the manifest's `license`, `author`
and `homepage` fields; the index carries them, and theme keywords include
`theme`, `light`/`dark` and the theme names. Use ids like `theme-<name>`.

## Language servers

An extension may contribute `contributes.languageServers`, an array of server
definitions:

| Field | Meaning |
| --- | --- |
| `id` | `[a-z0-9-]+`, unique within the extension, e.g. `rust-analyzer`. |
| `name` | Display name, e.g. `rust-analyzer`. |
| `languages` | Non-empty array of `{ id, extensions?, filenames? }`; `id` is `[a-z0-9-]+` (LSP `languageId`), extensions start with `.`, and each entry needs `extensions` or `filenames`. |
| `rootMarkers` | Optional array of files marking a project root, e.g. `["Cargo.toml"]`. |
| `command` | `{ program, args? }`; `program` must be a bare executable name (no slashes or leading `-`), looked up on `PATH` when Baton's own copy is not installed. |
| `install` | Optional object with exactly one of `download`, `npm`, or `go` (omit to use only a program already on `PATH`). |
| `initializationOptions` | Optional JSON value passed as LSP `initializationOptions`. |
| `settings` | Optional JSON object answering `workspace/configuration` by section. |
| `snippets` | Optional; `true` tells the server that snippets are supported, for servers that offer completion only then. They are inserted as plain text. |

### Pinning rules for `install`

Every install source must be pinned so Baton verifies or reproduces the exact
artifact before running it:

- **`download`**: `{ "download": { "version": "…", "targets": { "<platform>": { "url", "sha256", "size", "archive", "bin" } } } }`
  - Allowed `<platform>` keys: `macos-aarch64`, `macos-x86_64`, `linux-x86_64`,
    `linux-aarch64`, `windows-x86_64`.
  - `url` must be `https://…`; `sha256` must be 64 lowercase hex characters;
    `size` is the exact byte length (≤ 500 MB) checked alongside `sha256` before
    extraction.
  - `archive` is one of `none`, `gz`, `tarGz`, `zip`.
  - `bin` is a relative path inside the archive (or the output filename for
    `none`/`gz`).
- **`npm`**: `{ "npm": { "packages": { "<name>": "<x.y.z>" }, "bin": "<cmd>" } }`
  - Package versions must be exact (`x.y.z` with optional `-prerelease`); ranges
    (`^`, `~`, `*`) and dist-tags (`latest`) are rejected.
  - Baton runs `npm install --ignore-scripts --no-audit --no-fund --omit=dev`
    into its own data directory and launches the resolved JS file via `node`.
- **`go`**: `{ "go": { "module": "<module>", "version": "v<x.y.z>", "bin": "<cmd>" } }`
  - `version` must be a `v`-prefixed exact version (no `latest`). Baton runs
    `go install <module>@<version>` with `GOBIN` inside its data directory.

## Adding a language extension

1. Create `extensions/lang-<name>/extension.json` with the manifest above and a
   language entry using a legacy mode or a simple-mode JSON file.
2. For a legacy mode, confirm the module and export exist:
   `grep -n "^export" node_modules/@codemirror/legacy-modes/mode/<mode>.js`.
3. Run `npm run extensions:index` to regenerate `extensions/index.json`.
4. Commit the folder and the regenerated index.

Use ids like `lang-<name>`; the index sorts extensions by id.
