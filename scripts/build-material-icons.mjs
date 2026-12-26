#!/usr/bin/env node
// Generates extensions/icons-material/icons.json (and copies LICENSE) from an
// unpacked `material-icon-theme` npm package directory.
// Usage: node scripts/build-material-icons.mjs <unpacked-package-dir>

import { copyFile, mkdir, readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { validateFileIconsData, validateFileIconSvg } from "./build-extension-index.mjs";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const OUT_DIR = path.join(ROOT, "extensions", "icons-material");
const MAX_OUTPUT_BYTES = 900 * 1024;

// Curated ~280-330 icons: mainstream languages, configs, package managers, docs,
// media, archives, Docker, git, CI, AI tools, and common folders.
const WANTED_FILE_ICONS = [
  "file",
  // Mainstream languages
  "rust",
  "typescript",
  "typescript-def",
  "javascript",
  "javascript-map",
  "react",
  "react_ts",
  "python",
  "python-misc",
  "go",
  "go-mod",
  "c",
  "h",
  "cpp",
  "hpp",
  "csharp",
  "java",
  "kotlin",
  "swift",
  "ruby",
  "php",
  "html",
  "css",
  "css-map",
  "sass",
  "less",
  "stylus",
  "postcss",
  "json",
  "yaml",
  "toml",
  "toml_light",
  "xml",
  "markdown",
  "mdx",
  "lua",
  "perl",
  "r",
  "scala",
  "dart",
  "elixir",
  "erlang",
  "haskell",
  "clojure",
  "fsharp",
  "groovy",
  "nix",
  "ocaml",
  "zig",
  "vlang",
  "nim",
  "julia",
  "gleam",
  "crystal",
  "crystal_light",
  "solidity",
  "vue",
  "svelte",
  "astro",
  "angular",
  "graphql",
  "proto",
  "prisma",
  "terraform",
  "hcl",
  "hcl_light",
  "shader",
  "webassembly",
  "assembly",
  "objective-c",
  "objective-cpp",
  "latex",
  "tex",
  "powershell",
  "console",
  "makefile",
  "cmake",
  "gradle",
  "bazel",
  "meson",
  "nginx",
  "vim",
  "diff",
  "log",
  "document",
  "table",
  "database",
  "jupyter",
  "django",
  "jinja",
  "jinja_light",
  "handlebars",
  "pug",
  "twig",
  "liquid",
  "razor",
  "haml",
  "slim",
  "coffee",
  "elm",
  "rescript",
  "purescript",
  "dhall",
  "cue",
  "lean",
  "typst",
  "asciidoc",
  "org",
  // Tests & quality
  "test-ts",
  "test-js",
  "test-jsx",
  "test-python",
  "storybook",
  "vitest",
  "jest",
  "cypress",
  "playwright",
  "mocha",
  // Config, tooling, package managers, frameworks
  "nodejs",
  "npm",
  "pnpm",
  "pnpm_light",
  "yarn",
  "bun",
  "bun_light",
  "deno",
  "deno_light",
  "tsconfig",
  "jsconfig",
  "babel",
  "webpack",
  "vite",
  "rollup",
  "esbuild",
  "parcel",
  "turborepo",
  "turborepo_light",
  "nx",
  "lerna",
  "eslint",
  "prettier",
  "biome",
  "stylelint",
  "stylelint_light",
  "editorconfig",
  "tailwindcss",
  "next",
  "next_light",
  "nuxt",
  "remix",
  "remix_light",
  "gatsby",
  "tauri",
  "electron",
  "capacitor",
  "expo",
  "expo_light",
  "flutter",
  "android",
  "apple",
  "firebase",
  "supabase",
  "vercel",
  "vercel_light",
  "netlify",
  "netlify_light",
  "cloudflare",
  "docker",
  "kubernetes",
  "helm",
  "ansible",
  "vagrant",
  "git",
  "github-actions-workflow",
  "gitlab",
  "circleci",
  "circleci_light",
  "jenkins",
  "azure-pipelines",
  "travis",
  "dependabot",
  "renovate",
  "husky",
  "lefthook",
  "commitlint",
  "semantic-release",
  "semantic-release_light",
  "changesets",
  "poetry",
  "uv",
  "ruff",
  "gemfile",
  "rubocop",
  "rubocop_light",
  "laravel",
  "settings",
  "tune",
  "lock",
  "key",
  "certificate",
  "robots",
  "favicon",
  "openapi",
  "openapi_light",
  "swagger",
  "http",
  "sentry",
  "redis",
  "drizzle",
  "sequelize",
  // AI / agents
  "claude",
  "copilot",
  "copilot_light",
  "cursor",
  "cursor_light",
  "gemini",
  "agent",
  "instructions",
  "skill",
  // Docs, media, archives, fonts, binary
  "readme",
  "license",
  "changelog",
  "contributing",
  "authors",
  "conduct",
  "security",
  "todo",
  "pdf",
  "word",
  "powerpoint",
  "image",
  "svg",
  "video",
  "audio",
  "font",
  "zip",
  "exe",
  "lib",
  "3d",
  "figma",
  "blender",
  "adobe-photoshop",
  "adobe-photoshop_light",
  "adobe-illustrator",
  "adobe-illustrator_light",
  "uml",
  "uml_light",
  "mermaid",
  "drawio",
  "excalidraw",
];

// Folder base names (adds both `folder-<name>` and `folder-<name>-open` when present).
const WANTED_FOLDERS = [
  "src",
  "src-tauri",
  "test",
  "docs",
  "node",
  "target",
  "dist",
  "resource",
  "components",
  "scripts",
  "public",
  "config",
  "lib",
  "packages",
  "utils",
  "hook",
  "store",
  "views",
  "routes",
  "api",
  "server",
  "client",
  "app",
  "core",
  "shared",
  "typescript",
  "javascript",
  "css",
  "sass",
  "images",
  "svg",
  "font",
  "audio",
  "video",
  "i18n",
  "database",
  "migrations",
  "prisma",
  "graphql",
  "proto",
  "docker",
  "kubernetes",
  "terraform",
  "ci",
  "gh-workflows",
  "github",
  "gitlab",
  "git",
  "vscode",
  "cursor",
  "claude",
  "husky",
  "tools",
  "examples",
  "template",
  "mock",
  "coverage",
  "log",
  "temp",
  "backup",
  "archive",
  "private",
  "secure",
  "keys",
  "plugin",
  "middleware",
  "controller",
  "functions",
  "layout",
  "ui",
  "theme",
  "context",
  "event",
  "tasks",
  "rules",
  "prompts",
  "skills",
  "rust",
  "python",
  "go",
  "java",
  "kotlin",
  "swift",
  "php",
  "ruby",
  "vue",
  "svelte",
  "next",
  "nuxt",
  "android",
  "ios",
  "macos",
  "linux",
  "windows",
  "desktop",
  "mobile",
  "storybook",
  "cypress",
  "benchmark",
  "debug",
  "other",
  "content",
  "markdown",
  "json",
  "environment",
  "aws",
  "firebase",
  "supabase",
  "vercel",
  "netlify",
  "cloudflare",
  "nginx",
  "helm",
  "ansible",
  "gradle",
  "zed",
];

// Explicit fallback mappings for VS Code `languageIds` -> extensions (since Baton
// matches by filename/extension rather than VS Code languageId) plus key filenames.
const LANGUAGE_ID_EXTENSIONS = {
  rust: ["rs"],
  python: ["py", "pyi", "pyw"],
  go: ["go"],
  typescript: ["ts", "mts", "cts"],
  typescriptreact: ["tsx"],
  javascript: ["js", "mjs", "cjs"],
  javascriptreact: ["jsx"],
  c: ["c"],
  cpp: ["cpp", "cc", "cxx", "hpp", "hh", "hxx"],
  "objective-c": ["m"],
  "objective-cpp": ["mm"],
  csharp: ["cs"],
  java: ["java"],
  swift: ["swift"],
  ruby: ["rb", "rake", "gemspec"],
  php: ["php"],
  html: ["html", "htm", "xhtml"],
  css: ["css"],
  scss: ["scss"],
  sass: ["sass"],
  less: ["less"],
  json: ["json", "jsonl"],
  jsonc: ["jsonc"],
  json5: ["json5"],
  yaml: ["yaml", "yml"],
  toml: ["toml"],
  xml: ["xml", "xsl", "xslt", "plist"],
  markdown: ["md", "markdown"],
  sql: ["sql"],
  shellscript: ["sh", "bash", "zsh", "fish", "ksh"],
  bat: ["bat", "cmd"],
  powershell: ["ps1", "psm1", "psd1"],
  lua: ["lua"],
  perl: ["pl", "pm"],
  r: ["r", "rmd"],
  scala: ["scala", "sc"],
  dart: ["dart"],
  elixir: ["ex", "exs"],
  erlang: ["erl", "hrl"],
  haskell: ["hs", "lhs"],
  clojure: ["clj", "cljs", "cljc", "edn"],
  fsharp: ["fs", "fsi", "fsx"],
  groovy: ["groovy"],
  nix: ["nix"],
  vue: ["vue"],
  svelte: ["svelte"],
  graphql: ["graphql", "gql"],
  proto: ["proto"],
  terraform: ["tf", "tfvars"],
  hcl: ["hcl"],
  latex: ["tex", "ltx"],
  csv: ["csv"],
  tsv: ["tsv"],
  svg: ["svg"],
  pdf: ["pdf"],
  plaintext: ["txt"],
  log: ["log"],
  ini: ["ini", "cfg", "conf"],
  diff: ["diff", "patch"],
  shaderlab: ["shader"],
  hlsl: ["hlsl"],
  glsl: ["glsl", "vert", "frag"],
  wgsl: ["wgsl"],
  nginx: ["nginx"],
  cue: ["cue"],
  lean: ["lean"],
  jinja: ["jinja", "jinja2", "j2"],
  handlebars: ["hbs", "handlebars"],
  pug: ["pug", "jade"],
  twig: ["twig"],
  coffeescript: ["coffee"],
  elm: ["elm"],
  rescript: ["res", "resi"],
  purescript: ["purs"],
  dhall: ["dhall"],
  nim: ["nim"],
  julia: ["jl"],
  v: ["v"],
  viml: ["vim"],
  jupyter: ["ipynb"],
};

const EXTRA_FILE_NAMES = {
  "cargo.toml": "rust",
  "cargo.lock": "lock",
  ".env": "tune",
  ".env.local": "tune",
  ".env.example": "tune",
  ".env.development": "tune",
  ".env.production": "tune",
  ".env.test": "tune",
  "claude.md": "claude",
  "composer.json": "php",
  "composer.lock": "lock",
  "flake.nix": "nix",
  "flake.lock": "lock",
  "package-lock.json": "npm",
};

function sortObject(obj) {
  const out = {};
  for (const key of Object.keys(obj).sort()) {
    out[key] = obj[key];
  }
  return out;
}

function buildWantedSet(defs) {
  const wanted = new Set(["file", "folder", "folder-open"]);
  for (const id of WANTED_FILE_ICONS) {
    if (defs[id]) wanted.add(id);
  }
  for (const base of WANTED_FOLDERS) {
    for (const candidate of [
      `folder-${base}`,
      `folder-${base}-open`,
      `folder-${base}_light`,
      `folder-${base}-open_light`,
    ]) {
      if (defs[candidate]) wanted.add(candidate);
    }
  }
  return wanted;
}

function filterMap(source, iconSet, isExtension) {
  const out = {};
  for (const [rawKey, icon] of Object.entries(source ?? {})) {
    if (!iconSet.has(icon)) continue;
    const key = rawKey.toLowerCase();
    if (!key) continue;
    if (isExtension && key.startsWith(".")) continue;
    out[key] = icon;
  }
  return out;
}

async function main() {
  const pkgDir = process.argv[2];
  if (!pkgDir) {
    console.error("Usage: node scripts/build-material-icons.mjs <unpacked-package-dir>");
    process.exit(1);
  }
  const absPkg = path.resolve(pkgDir);
  const jsonPath = path.join(absPkg, "dist", "material-icons.json");
  const raw = JSON.parse(await readFile(jsonPath, "utf8"));
  const defs = raw.iconDefinitions ?? {};
  const wanted = buildWantedSet(defs);

  const icons = {};
  for (const name of [...wanted].sort()) {
    const def = defs[name];
    if (!def?.iconPath) continue;
    const svgPath = path.resolve(path.dirname(jsonPath), def.iconPath);
    if (!svgPath.startsWith(absPkg + path.sep)) {
      throw new Error(`SVG path escapes package dir: ${def.iconPath}`);
    }
    const svg = (await readFile(svgPath, "utf8")).trim();
    validateFileIconSvg(svg, `material-icon-theme:${name}`);
    icons[name] = svg;
  }
  const iconSet = new Set(Object.keys(icons));

  const fileNames = filterMap(raw.fileNames, iconSet, false);
  const fileExtensions = filterMap(raw.fileExtensions, iconSet, true);
  const folderNames = filterMap(raw.folderNames, iconSet, false);
  const folderNamesOpen = filterMap(raw.folderNamesExpanded, iconSet, false);

  // Fill in extensions mapped via VS Code languageIds when missing from fileExtensions.
  for (const [langId, exts] of Object.entries(LANGUAGE_ID_EXTENSIONS)) {
    const icon = raw.languageIds?.[langId];
    if (!icon || !iconSet.has(icon)) continue;
    for (const ext of exts) {
      if (!fileExtensions[ext]) fileExtensions[ext] = icon;
    }
  }
  for (const [name, icon] of Object.entries(EXTRA_FILE_NAMES)) {
    if (!fileNames[name] && iconSet.has(icon)) fileNames[name] = icon;
  }

  const lightRaw = raw.light ?? {};
  const light = {};
  const lightFileNames = filterMap(lightRaw.fileNames, iconSet, false);
  const lightFileExts = filterMap(lightRaw.fileExtensions, iconSet, true);
  const lightFolderNames = filterMap(lightRaw.folderNames, iconSet, false);
  const lightFolderNamesOpen = filterMap(lightRaw.folderNamesExpanded, iconSet, false);
  if (Object.keys(lightFileNames).length > 0) light.fileNames = sortObject(lightFileNames);
  if (Object.keys(lightFileExts).length > 0) light.fileExtensions = sortObject(lightFileExts);
  if (Object.keys(lightFolderNames).length > 0) light.folderNames = sortObject(lightFolderNames);
  if (Object.keys(lightFolderNamesOpen).length > 0) light.folderNamesOpen = sortObject(lightFolderNamesOpen);

  const output = {
    icons: sortObject(icons),
    file: "file",
    folder: "folder",
    folderOpen: "folder-open",
    fileNames: sortObject(fileNames),
    fileExtensions: sortObject(fileExtensions),
    folderNames: sortObject(folderNames),
    folderNamesOpen: sortObject(folderNamesOpen),
    ...(Object.keys(light).length > 0 ? { light } : {}),
  };

  validateFileIconsData(output, "icons-material/icons.json");

  const serialized = `${JSON.stringify(output)}\n`;
  const bytes = Buffer.byteLength(serialized, "utf8");
  if (bytes > MAX_OUTPUT_BYTES) {
    throw new Error(`icons.json is ${bytes} bytes, exceeding ${MAX_OUTPUT_BYTES} byte budget`);
  }

  await mkdir(OUT_DIR, { recursive: true });
  await writeFile(path.join(OUT_DIR, "icons.json"), serialized);

  const licenseSrc = path.join(absPkg, "LICENSE");
  await copyFile(licenseSrc, path.join(OUT_DIR, "LICENSE"));

  console.log(
    `build-material-icons: wrote ${Object.keys(icons).length} icons (${(bytes / 1024).toFixed(1)} KB, ` +
      `${Object.keys(fileNames).length} fileNames, ${Object.keys(fileExtensions).length} fileExtensions, ` +
      `${Object.keys(folderNames).length} folderNames) to extensions/icons-material/icons.json`,
  );
}

main().catch((error) => {
  console.error(`build-material-icons: ${error.message}`);
  process.exit(1);
});
