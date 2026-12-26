#!/usr/bin/env node
// Builds extensions/index.json from the extension folders.
// Node ESM with no dependencies: run with `npm run extensions:index`.

import { createHash } from "node:crypto";
import { readFile, readdir, stat, writeFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const EXTENSIONS_DIR = path.join(ROOT, "extensions");
const INDEX_PATH = path.join(EXTENSIONS_DIR, "index.json");
const MAX_FILE_SIZE = 1024 * 1024;
const MAX_SVG_BYTES = 64 * 1024;
const MAX_DOWNLOAD_SIZE = 500 * 1024 * 1024;
const MAX_DOWNLOAD_ARGS = 64;
const MAX_DOWNLOAD_ARG_BYTES = 1024;
const ID_RE = /^[a-z0-9-]+$/;
/** Matches `baton_ext::manifest::valid_id`: ASCII letters, digits, `.`, `-`, `_`, up to 64 chars. */
const EXT_ITEM_ID_RE = /^[A-Za-z0-9._-]{1,64}$/;
const CODE_API = 1;
const MAX_CODE_VIEWS = 16;
const MAX_CODE_COMMANDS = 100;
const VIEW_PLACES = new Set(["side", "tab"]);
/** LSP language ids may have dots, e.g. `go.mod`. */
const LANGUAGE_ID_RE = /^[a-z0-9._+-]+$/;
const VERSION_RE = /^\d+\.\d+\.\d+$/;
const SHA256_RE = /^[0-9a-f]{64}$/;
const NPM_PKG_RE = /^(@[a-z0-9-~][a-z0-9-._~]*\/)?[a-z0-9-~][a-z0-9-._~]*$/;
const NPM_VER_RE = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$/;
const GO_MOD_CHARS_RE = /^[A-Za-z0-9._~/-]+$/;
const GO_VER_RE = /^v\d+\.\d+\.\d+(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?(?:\+incompatible)?$/;

export const SERVER_PLATFORMS = new Set([
  "macos-aarch64",
  "macos-x86_64",
  "linux-x86_64",
  "linux-aarch64",
  "windows-x86_64",
]);
export const SERVER_ARCHIVES = new Set(["none", "gz", "tarGz", "zip"]);

const THEME_COLOR_KEYS = new Set([
  "bg", "sidebar", "surface", "surface-2", "surface-3", "hover", "border",
  "text", "text-2", "muted",
  "accent", "accent-soft", "on-accent", "brand", "brand-soft",
  "danger", "danger-soft", "ok", "warn", "add-bg", "del-bg", "code-bg",
]);
const THEME_SYNTAX_KEYS = new Set([
  "keyword", "string", "comment", "number", "type", "func", "var", "prop", "op", "tag", "heading",
]);
const THEME_TERMINAL_KEYS = new Set([
  "background", "foreground", "cursor", "selection",
  "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
  "brightBlack", "brightRed", "brightGreen", "brightYellow", "brightBlue", "brightMagenta", "brightCyan", "brightWhite",
]);
const RGB_PART = "(?:25[0-5]|2[0-4]\\d|1?\\d?\\d)";
const COLOR_RE = /^#(?:[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$/;
const RGB_RE = new RegExp(
  `^rgb\\(\\s*${RGB_PART}\\s+${RGB_PART}\\s+${RGB_PART}\\s*\\/\\s*(?:100|[1-9]?\\d)%\\s*\\)$`,
);

function fail(message) {
  throw new Error(message);
}

function isPlainObject(value) {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function sha256(bytes) {
  return createHash("sha256").update(bytes).digest("hex");
}

function compareStrings(a, b) {
  return a < b ? -1 : a > b ? 1 : 0;
}

function isValidProgramName(value) {
  return (
    typeof value === "string" &&
    value.length > 0 &&
    value.length <= 128 &&
    value === value.trim() &&
    !value.startsWith("-") &&
    value !== "." &&
    value !== ".." &&
    !value.includes("/") &&
    !value.includes("\\") &&
    !value.includes("\0")
  );
}

function isValidRelPath(value) {
  if (
    typeof value !== "string" ||
    value.length === 0 ||
    value.length > 256 ||
    value.includes("\\") ||
    value.includes("\0") ||
    value.startsWith("/")
  ) {
    return false;
  }
  const parts = value.split("/");
  if (parts[0].includes(":")) return false;
  return parts.every((seg) => seg.length > 0 && seg !== "." && seg !== "..");
}

function isValidHttpsUrl(value) {
  if (typeof value !== "string") return false;
  try {
    const parsed = new URL(value);
    return parsed.protocol === "https:" && parsed.hostname.length > 0;
  } catch {
    return false;
  }
}

function isValidGoModule(value) {
  if (
    typeof value !== "string" ||
    value.length === 0 ||
    value.length > 256 ||
    value.startsWith("-") ||
    value.startsWith("/") ||
    value.endsWith("/") ||
    !GO_MOD_CHARS_RE.test(value)
  ) {
    return false;
  }
  const segments = value.split("/");
  if (!segments[0].includes(".")) return false;
  return segments.every((seg) => seg.length > 0 && seg !== "." && seg !== ".." && !seg.startsWith("-"));
}

async function listFiles(dir, prefix = "") {
  const entries = await readdir(dir, { withFileTypes: true });
  entries.sort((a, b) => compareStrings(a.name, b.name));
  const files = [];
  for (const entry of entries) {
    const rel = prefix ? `${prefix}/${entry.name}` : entry.name;
    const abs = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      files.push(...(await listFiles(abs, rel)));
    } else if (entry.isFile()) {
      files.push({ abs, rel });
    } else {
      fail(`${rel}: only regular files and folders are allowed`);
    }
  }
  return files;
}

function checkStringList(value, where, prefix) {
  if (value === undefined) return;
  if (!Array.isArray(value) || value.length === 0) {
    fail(`${where} must be a non-empty array`);
  }
  for (const item of value) {
    if (typeof item !== "string" || !item.trim()) {
      fail(`${where} must contain non-empty strings`);
    }
    if (prefix && !item.startsWith(prefix)) {
      fail(`${where}: "${item}" must start with "${prefix}"`);
    }
  }
}

async function validateLanguage(extensionId, index, language, dir) {
  const where = `${extensionId}: contributes.languages[${index}]`;
  if (!isPlainObject(language)) fail(`${where} must be an object`);
  if (typeof language.id !== "string" || !ID_RE.test(language.id)) {
    fail(`${where}.id must match ${ID_RE}`);
  }
  if (typeof language.name !== "string" || !language.name.trim()) {
    fail(`${where}.name is required`);
  }
  checkStringList(language.extensions, `${where}.extensions`, ".");
  checkStringList(language.filenames, `${where}.filenames`);

  const grammar = language.grammar;
  if (!isPlainObject(grammar)) fail(`${where}.grammar is required`);

  const hasLegacy = grammar.legacyMode !== undefined;
  const hasSimple = grammar.simpleMode !== undefined;
  if (hasLegacy === hasSimple) {
    fail(`${where}.grammar must have exactly one of legacyMode or simpleMode`);
  }

  if (hasLegacy) {
    if (!isPlainObject(grammar.legacyMode)) {
      fail(`${where}.grammar.legacyMode must be an object`);
    }
    if (typeof grammar.legacyMode.mode !== "string" || !grammar.legacyMode.mode) {
      fail(`${where}.grammar.legacyMode.mode is required`);
    }
    if (
      grammar.legacyMode.export !== undefined &&
      (typeof grammar.legacyMode.export !== "string" || !grammar.legacyMode.export)
    ) {
      fail(`${where}.grammar.legacyMode.export must be a non-empty string when given`);
    }
    return;
  }

  const rel = grammar.simpleMode;
  if (typeof rel !== "string" || !rel) {
    fail(`${where}.grammar.simpleMode must be a file path`);
  }
  if (path.isAbsolute(rel) || rel.split(/[\\/]/).includes("..")) {
    fail(`${where}.grammar.simpleMode must be a relative path without ".."`);
  }
  const base = path.resolve(dir);
  const abs = path.resolve(base, rel);
  if (abs !== base && !abs.startsWith(base + path.sep)) {
    fail(`${where}.grammar.simpleMode escapes the extension folder`);
  }
  let text;
  try {
    text = await readFile(abs, "utf8");
  } catch {
    fail(`${where}.grammar.simpleMode: ${rel} not found`);
  }
  let simple;
  try {
    simple = JSON.parse(text);
  } catch (error) {
    fail(`${where}.grammar.simpleMode: ${rel} is not valid JSON (${error.message})`);
  }
  if (
    !isPlainObject(simple) ||
    !isPlainObject(simple.states) ||
    !Array.isArray(simple.states.start) ||
    simple.states.start.length === 0
  ) {
    fail(`${where}.grammar.simpleMode: ${rel} must have a non-empty states.start array`);
  }
}

export function validateLanguageServer(extensionId, index, server) {
  const where = `${extensionId}: contributes.languageServers[${index}]`;
  if (!isPlainObject(server)) fail(`${where} must be an object`);
  if (typeof server.id !== "string" || server.id.length > 64 || !ID_RE.test(server.id)) {
    fail(`${where}.id must match ${ID_RE}`);
  }
  if (typeof server.name !== "string" || !server.name.trim()) {
    fail(`${where}.name is required`);
  }
  if (!Array.isArray(server.languages) || server.languages.length === 0) {
    fail(`${where}.languages must be a non-empty array`);
  }
  for (const [li, lang] of server.languages.entries()) {
    const lwhere = `${where}.languages[${li}]`;
    if (!isPlainObject(lang)) fail(`${lwhere} must be an object`);
    if (typeof lang.id !== "string" || lang.id.length > 64 || !LANGUAGE_ID_RE.test(lang.id)) {
      fail(`${lwhere}.id must match ${LANGUAGE_ID_RE}`);
    }
    const exts = lang.extensions ?? [];
    const fnames = lang.filenames ?? [];
    if (!Array.isArray(exts)) fail(`${lwhere}.extensions must be an array`);
    if (!Array.isArray(fnames)) fail(`${lwhere}.filenames must be an array`);
    if (exts.length === 0 && fnames.length === 0) {
      fail(`${lwhere} must have extensions or filenames`);
    }
    for (const ext of exts) {
      if (
        typeof ext !== "string" ||
        ext.length < 2 ||
        !ext.startsWith(".") ||
        /[\s/\\\0]/.test(ext)
      ) {
        fail(`${lwhere}.extensions: "${ext}" must start with "."`);
      }
    }
    for (const fname of fnames) {
      if (typeof fname !== "string" || !fname.trim() || /[/\\\0]/.test(fname)) {
        fail(`${lwhere}.filenames: "${fname}" must be a bare filename`);
      }
    }
  }
  if (server.rootMarkers !== undefined) {
    if (!Array.isArray(server.rootMarkers)) fail(`${where}.rootMarkers must be an array`);
    for (const marker of server.rootMarkers) {
      if (typeof marker !== "string" || !marker.trim() || marker.includes("\0")) {
        fail(`${where}.rootMarkers must contain non-empty strings`);
      }
    }
  }
  if (!isPlainObject(server.command)) fail(`${where}.command is required`);
  if (!isValidProgramName(server.command.program)) {
    fail(`${where}.command.program must be a bare program name`);
  }
  if (server.command.args !== undefined) {
    if (!Array.isArray(server.command.args) || !server.command.args.every((a) => typeof a === "string")) {
      fail(`${where}.command.args must be an array of strings`);
    }
  }
  if (server.snippets !== undefined && typeof server.snippets !== "boolean") {
    fail(`${where}.snippets must be true or false`);
  }
  if (server.settings !== undefined && server.settings !== null && !isPlainObject(server.settings)) {
    fail(`${where}.settings must be an object`);
  }
  if (server.install === undefined || server.install === null) return;
  if (!isPlainObject(server.install)) fail(`${where}.install must be an object`);
  const keys = Object.keys(server.install);
  if (keys.length !== 1 || !["npm", "download", "go"].includes(keys[0])) {
    fail(`${where}.install must have exactly one of npm, download, or go`);
  }
  const kind = keys[0];
  const spec = server.install[kind];
  const iwhere = `${where}.install.${kind}`;
  if (!isPlainObject(spec)) fail(`${iwhere} must be an object`);

  if (kind === "npm") {
    if (!isPlainObject(spec.packages) || Object.keys(spec.packages).length === 0) {
      fail(`${iwhere}.packages must be a non-empty object`);
    }
    for (const [pkg, ver] of Object.entries(spec.packages)) {
      if (pkg.length > 214 || !NPM_PKG_RE.test(pkg)) {
        fail(`${iwhere}.packages: invalid npm package name "${pkg}"`);
      }
      if (typeof ver !== "string" || !NPM_VER_RE.test(ver)) {
        fail(`${iwhere}.packages["${pkg}"]: version "${ver}" must be an exact x.y.z version`);
      }
    }
    if (!isValidProgramName(spec.bin)) {
      fail(`${iwhere}.bin must be a bare program name`);
    }
  } else if (kind === "download") {
    if (
      typeof spec.version !== "string" ||
      spec.version.length === 0 ||
      spec.version.length > 64 ||
      /[\s\x00-\x1f\x7f]/.test(spec.version)
    ) {
      fail(`${iwhere}.version must be a non-empty version string`);
    }
    if (!isPlainObject(spec.targets) || Object.keys(spec.targets).length === 0) {
      fail(`${iwhere}.targets must be a non-empty object`);
    }
    for (const [platform, target] of Object.entries(spec.targets)) {
      const twhere = `${iwhere}.targets["${platform}"]`;
      if (!SERVER_PLATFORMS.has(platform)) {
        fail(`${twhere}: unsupported platform "${platform}"`);
      }
      if (!isPlainObject(target)) fail(`${twhere} must be an object`);
      if (!isValidHttpsUrl(target.url)) {
        fail(`${twhere}.url must be an https URL`);
      }
      if (typeof target.sha256 !== "string" || !SHA256_RE.test(target.sha256)) {
        fail(`${twhere}.sha256 must be 64 lowercase hex characters`);
      }
      if (!Number.isInteger(target.size) || target.size <= 0 || target.size > MAX_DOWNLOAD_SIZE) {
        fail(`${twhere}.size must be a positive integer <= ${MAX_DOWNLOAD_SIZE}`);
      }
      if (!SERVER_ARCHIVES.has(target.archive)) {
        fail(`${twhere}.archive must be one of none, gz, tarGz, zip`);
      }
      if (!isValidRelPath(target.bin)) {
        fail(`${twhere}.bin must be a safe relative path`);
      }
      if (target.args !== undefined) {
        if (!Array.isArray(target.args)) {
          fail(`${twhere}.args must be an array of strings`);
        }
        if (target.args.length > MAX_DOWNLOAD_ARGS) {
          fail(`${twhere}.args must have at most ${MAX_DOWNLOAD_ARGS} entries`);
        }
        for (const arg of target.args) {
          if (
            typeof arg !== "string" ||
            Buffer.byteLength(arg, "utf8") > MAX_DOWNLOAD_ARG_BYTES ||
            arg.includes("\0")
          ) {
            fail(`${twhere}.args entries must be strings <= ${MAX_DOWNLOAD_ARG_BYTES} bytes without NUL`);
          }
        }
      }
    }
  } else if (kind === "go") {
    if (!isValidGoModule(spec.module)) {
      fail(`${iwhere}.module "${spec.module}" is not a valid Go module path`);
    }
    if (typeof spec.version !== "string" || !GO_VER_RE.test(spec.version)) {
      fail(`${iwhere}.version "${spec.version}" must be a v-prefixed exact version`);
    }
    if (!isValidProgramName(spec.bin)) {
      fail(`${iwhere}.bin must be a bare program name`);
    }
  }
}

function isColor(value) {
  return typeof value === "string" && (COLOR_RE.test(value) || RGB_RE.test(value));
}

function validateThemeColors(extensionId, index, kind, colors, knownKeys) {
  const where = `${extensionId}: contributes.themes[${index}].${kind}`;
  if (!isPlainObject(colors)) fail(`${where} must be an object`);
  for (const [key, value] of Object.entries(colors)) {
    if (!knownKeys.has(key)) {
      console.warn(`build-extension-index: ${where}.${key} is not a known ${kind} key (ignored)`);
      continue;
    }
    if (!isColor(value)) {
      fail(`${where}.${key} must be #rrggbb, #rrggbbaa or rgb(r g b / NN%)`);
    }
  }
}

function validateTheme(extensionId, index, theme) {
  const where = `${extensionId}: contributes.themes[${index}]`;
  if (!isPlainObject(theme)) fail(`${where} must be an object`);
  if (typeof theme.id !== "string" || !ID_RE.test(theme.id)) {
    fail(`${where}.id must match ${ID_RE}`);
  }
  if (typeof theme.name !== "string" || !theme.name.trim()) {
    fail(`${where}.name is required`);
  }
  if (theme.type !== "light" && theme.type !== "dark") {
    fail(`${where}.type must be "light" or "dark"`);
  }
  if (!isPlainObject(theme.colors)) fail(`${where}.colors is required`);
  validateThemeColors(extensionId, index, "colors", theme.colors, THEME_COLOR_KEYS);
  if (theme.syntax !== undefined) {
    validateThemeColors(extensionId, index, "syntax", theme.syntax, THEME_SYNTAX_KEYS);
  }
  if (theme.terminal !== undefined) {
    validateThemeColors(extensionId, index, "terminal", theme.terminal, THEME_TERMINAL_KEYS);
  }
}

export function validateFileIconSvg(svg, where) {
  if (typeof svg !== "string" || svg.length === 0) {
    fail(`${where} must be a non-empty SVG string`);
  }
  const bytes = Buffer.byteLength(svg, "utf8");
  if (bytes > MAX_SVG_BYTES) {
    fail(`${where}: ${bytes} bytes exceeds the 64 KB SVG limit`);
  }
  const lower = svg.toLowerCase();
  if (!/<svg(?=[\s>/])/.test(lower)) {
    fail(`${where} must contain an <svg> element`);
  }
  for (const forbidden of ["<script", "<image", "<foreignobject", "<!doctype", "<!entity", "@import"]) {
    if (lower.includes(forbidden)) {
      fail(`${where} contains forbidden token "${forbidden}"`);
    }
  }
  let pos = 0;
  while ((pos = lower.indexOf("url(", pos)) !== -1) {
    const rest = lower.slice(pos + 4).trimStart();
    const inner = rest.startsWith('"') || rest.startsWith("'") ? rest.slice(1).trimStart() : rest;
    if (!inner.startsWith("#")) {
      fail(`${where} contains non-fragment url(...)`);
    }
    pos += 4;
  }
  pos = 0;
  while ((pos = lower.indexOf("href", pos)) !== -1) {
    const beforeOk = pos === 0 || /[\s:]/.test(lower[pos - 1]);
    if (beforeOk) {
      const rest = lower.slice(pos + 4).trimStart();
      if (rest.startsWith("=")) {
        const val = rest.slice(1).trimStart();
        const quote = val[0];
        if (quote !== '"' && quote !== "'") {
          fail(`${where} contains unquoted href attribute`);
        }
        const inner = val.slice(1).trimStart();
        if (!inner.startsWith("#")) {
          fail(`${where} contains non-fragment href attribute`);
        }
      }
    }
    pos += 4;
  }
}

export function validateFileIconsData(data, where) {
  if (!isPlainObject(data)) fail(`${where} must be a JSON object`);
  if (!isPlainObject(data.icons) || Object.keys(data.icons).length === 0) {
    fail(`${where}.icons must be a non-empty object`);
  }
  const iconNames = new Set();
  for (const [name, svg] of Object.entries(data.icons)) {
    if (!name.trim()) fail(`${where}.icons contains an empty icon name`);
    validateFileIconSvg(svg, `${where}.icons["${name}"]`);
    iconNames.add(name);
  }
  const checkRef = (obj, key, loc) => {
    if (obj[key] === undefined) return;
    if (typeof obj[key] !== "string" || !iconNames.has(obj[key])) {
      fail(`${loc}.${key} references missing icon "${obj[key]}"`);
    }
  };
  const checkMap = (obj, key, loc, isExtension) => {
    if (obj[key] === undefined) return;
    if (!isPlainObject(obj[key])) fail(`${loc}.${key} must be an object`);
    for (const [k, v] of Object.entries(obj[key])) {
      if (!k || k !== k.toLowerCase()) {
        fail(`${loc}.${key}["${k}"]: key must be non-empty lowercase`);
      }
      if (isExtension && k.startsWith(".")) {
        fail(`${loc}.${key}["${k}"]: extension must not start with "."`);
      }
      if (typeof v !== "string" || !iconNames.has(v)) {
        fail(`${loc}.${key}["${k}"] references missing icon "${v}"`);
      }
    }
  };
  checkRef(data, "file", where);
  checkRef(data, "folder", where);
  checkRef(data, "folderOpen", where);
  checkMap(data, "fileNames", where, false);
  checkMap(data, "fileExtensions", where, true);
  checkMap(data, "folderNames", where, false);
  checkMap(data, "folderNamesOpen", where, false);
  if (data.light !== undefined) {
    if (!isPlainObject(data.light)) fail(`${where}.light must be an object`);
    const lwhere = `${where}.light`;
    checkRef(data.light, "file", lwhere);
    checkRef(data.light, "folder", lwhere);
    checkRef(data.light, "folderOpen", lwhere);
    checkMap(data.light, "fileNames", lwhere, false);
    checkMap(data.light, "fileExtensions", lwhere, true);
    checkMap(data.light, "folderNames", lwhere, false);
    checkMap(data.light, "folderNamesOpen", lwhere, false);
  }
}

async function validateFileIcons(extensionId, index, entry, dir) {
  const where = `${extensionId}: contributes.fileIcons[${index}]`;
  if (!isPlainObject(entry)) fail(`${where} must be an object`);
  if (typeof entry.id !== "string" || entry.id.length > 64 || !ID_RE.test(entry.id)) {
    fail(`${where}.id must match ${ID_RE}`);
  }
  if (typeof entry.name !== "string" || !entry.name.trim()) {
    fail(`${where}.name is required`);
  }
  if (!isValidRelPath(entry.path)) {
    fail(`${where}.path must be a safe relative path`);
  }
  const base = path.resolve(dir);
  const abs = path.resolve(base, entry.path);
  if (abs !== base && !abs.startsWith(base + path.sep)) {
    fail(`${where}.path escapes the extension folder`);
  }
  let text;
  try {
    text = await readFile(abs, "utf8");
  } catch {
    fail(`${where}.path: ${entry.path} not found`);
  }
  if (Buffer.byteLength(text, "utf8") > MAX_FILE_SIZE) {
    fail(`${where}.path: ${entry.path} exceeds the 1 MB limit`);
  }
  let parsed;
  try {
    parsed = JSON.parse(text);
  } catch (error) {
    fail(`${where}.path: ${entry.path} is not valid JSON (${error.message})`);
  }
  validateFileIconsData(parsed, `${where} (${entry.path})`);
}

export function validateCodeSpec(extensionId, code) {
  const where = `${extensionId}: contributes.code`;
  if (!isPlainObject(code)) fail(`${where} must be an object`);
  if (!Number.isInteger(code.api) || code.api < 1 || code.api > CODE_API) {
    fail(`${where}.api must be 1`);
  }
  if (!isValidRelPath(code.main)) {
    fail(`${where}.main must be a safe relative path`);
  }
}

async function validateCode(extensionId, code, dir) {
  validateCodeSpec(extensionId, code);
  const where = `${extensionId}: contributes.code`;
  const base = path.resolve(dir);
  const abs = path.resolve(base, code.main);
  if (abs !== base && !abs.startsWith(base + path.sep)) {
    fail(`${where}.main escapes the extension folder`);
  }
  let info;
  try {
    info = await stat(abs);
  } catch {
    fail(`${where}.main: ${code.main} not found`);
  }
  if (!info.isFile()) {
    fail(`${where}.main: ${code.main} must be a file`);
  }
  if (info.size > MAX_FILE_SIZE) {
    fail(`${where}.main: ${code.main} exceeds the 1 MB limit`);
  }
}

export function validateViews(extensionId, views) {
  const where = `${extensionId}: contributes.views`;
  if (!Array.isArray(views)) fail(`${where} must be an array`);
  if (views.length > MAX_CODE_VIEWS) {
    fail(`${where} must have at most ${MAX_CODE_VIEWS} entries`);
  }
  const seen = new Set();
  for (const [index, view] of views.entries()) {
    const vwhere = `${where}[${index}]`;
    if (!isPlainObject(view)) fail(`${vwhere} must be an object`);
    if (typeof view.id !== "string" || !EXT_ITEM_ID_RE.test(view.id)) {
      fail(`${vwhere}.id must match ${EXT_ITEM_ID_RE}`);
    }
    if (seen.has(view.id)) {
      fail(`${vwhere}.id "${view.id}" is duplicated`);
    }
    seen.add(view.id);
    if (typeof view.title !== "string" || !view.title.trim()) {
      fail(`${vwhere}.title is required`);
    }
    if (view.icon !== undefined && (typeof view.icon !== "string" || !view.icon.trim())) {
      fail(`${vwhere}.icon must be a non-empty string when given`);
    }
    if (view.place !== undefined && !VIEW_PLACES.has(view.place)) {
      fail(`${vwhere}.place must be "side" or "tab"`);
    }
  }
}

export function validateCommands(extensionId, commands) {
  const where = `${extensionId}: contributes.commands`;
  if (!Array.isArray(commands)) fail(`${where} must be an array`);
  if (commands.length > MAX_CODE_COMMANDS) {
    fail(`${where} must have at most ${MAX_CODE_COMMANDS} entries`);
  }
  const seen = new Set();
  for (const [index, command] of commands.entries()) {
    const cwhere = `${where}[${index}]`;
    if (!isPlainObject(command)) fail(`${cwhere} must be an object`);
    if (typeof command.id !== "string" || !EXT_ITEM_ID_RE.test(command.id)) {
      fail(`${cwhere}.id must match ${EXT_ITEM_ID_RE}`);
    }
    if (seen.has(command.id)) {
      fail(`${cwhere}.id "${command.id}" is duplicated`);
    }
    seen.add(command.id);
    if (typeof command.title !== "string" || !command.title.trim()) {
      fail(`${cwhere}.title is required`);
    }
  }
}

export function kindsFor(contributes) {
  return Object.keys(contributes)
    .filter((kind) => {
      const value = contributes[kind];
      if (kind === "code") return isPlainObject(value);
      return Array.isArray(value) && value.length > 0;
    })
    .sort(compareStrings);
}

export function keywordsFor(languages, themes, languageServers, fileIcons, views, commands) {
  const keywords = [];
  const add = (value) => {
    if (typeof value === "string" && value.trim() && !keywords.includes(value)) {
      keywords.push(value);
    }
  };
  for (const language of languages ?? []) {
    add(language.id);
    for (const extension of language.extensions ?? []) add(extension);
    for (const filename of language.filenames ?? []) add(filename);
  }
  if (themes && themes.length > 0) {
    add("theme");
    for (const theme of themes) {
      add(theme.type);
      add(theme.id);
      add(theme.name);
    }
  }
  for (const server of languageServers ?? []) {
    add(server.id);
    add(server.name);
    for (const language of server.languages ?? []) {
      add(language.id);
      for (const extension of language.extensions ?? []) add(extension);
      for (const filename of language.filenames ?? []) add(filename);
    }
  }
  if (fileIcons && fileIcons.length > 0) {
    add("icons");
    add("아이콘");
    for (const item of fileIcons) {
      add(item.id);
      add(item.name);
    }
  }
  for (const view of views ?? []) {
    add(view.id);
    add(view.title);
  }
  for (const command of commands ?? []) {
    add(command.id);
    add(command.title);
  }
  return keywords;
}

async function loadExtension(folderName) {
  const dir = path.join(EXTENSIONS_DIR, folderName);
  const manifestPath = path.join(dir, "extension.json");

  let raw;
  try {
    raw = await readFile(manifestPath, "utf8");
  } catch {
    fail(`${folderName}: missing extension.json`);
  }

  let manifest;
  try {
    manifest = JSON.parse(raw);
  } catch (error) {
    fail(`${folderName}/extension.json: invalid JSON (${error.message})`);
  }
  if (!isPlainObject(manifest)) fail(`${folderName}/extension.json must be an object`);

  if (typeof manifest.id !== "string" || !ID_RE.test(manifest.id)) {
    fail(`${folderName}: manifest id must match ${ID_RE}`);
  }
  if (manifest.id !== folderName) {
    fail(`${folderName}: manifest id "${manifest.id}" must equal the folder name`);
  }
  if (typeof manifest.name !== "string" || !manifest.name.trim()) {
    fail(`${folderName}: manifest name is required`);
  }
  if (typeof manifest.version !== "string" || !VERSION_RE.test(manifest.version)) {
    fail(`${folderName}: manifest version must be x.y.z`);
  }
  if (!isPlainObject(manifest.contributes)) {
    fail(`${folderName}: manifest contributes must be an object`);
  }

  const languages = manifest.contributes.languages;
  if (languages !== undefined) {
    if (!Array.isArray(languages) || languages.length === 0) {
      fail(`${folderName}: contributes.languages must be a non-empty array`);
    }
    for (const [index, language] of languages.entries()) {
      await validateLanguage(manifest.id, index, language, dir);
    }
  }

  const themes = manifest.contributes.themes;
  if (themes !== undefined) {
    if (!Array.isArray(themes) || themes.length === 0) {
      fail(`${folderName}: contributes.themes must be a non-empty array`);
    }
    const themeIds = new Set();
    for (const [index, theme] of themes.entries()) {
      validateTheme(manifest.id, index, theme);
      if (themeIds.has(theme.id)) {
        fail(`${folderName}: contributes.themes[${index}].id "${theme.id}" is duplicated`);
      }
      themeIds.add(theme.id);
    }
  }

  const languageServers = manifest.contributes.languageServers;
  if (languageServers !== undefined) {
    if (!Array.isArray(languageServers) || languageServers.length === 0) {
      fail(`${folderName}: contributes.languageServers must be a non-empty array`);
    }
    const serverIds = new Set();
    for (const [index, server] of languageServers.entries()) {
      validateLanguageServer(manifest.id, index, server);
      if (serverIds.has(server.id)) {
        fail(`${folderName}: contributes.languageServers[${index}].id "${server.id}" is duplicated`);
      }
      serverIds.add(server.id);
    }
  }

  const fileIcons = manifest.contributes.fileIcons;
  if (fileIcons !== undefined) {
    if (!Array.isArray(fileIcons) || fileIcons.length === 0) {
      fail(`${folderName}: contributes.fileIcons must be a non-empty array`);
    }
    const iconIds = new Set();
    for (const [index, item] of fileIcons.entries()) {
      await validateFileIcons(manifest.id, index, item, dir);
      if (iconIds.has(item.id)) {
        fail(`${folderName}: contributes.fileIcons[${index}].id "${item.id}" is duplicated`);
      }
      iconIds.add(item.id);
    }
  }

  const code = manifest.contributes.code;
  if (code !== undefined) {
    await validateCode(manifest.id, code, dir);
  }

  const views = manifest.contributes.views;
  if (views !== undefined) {
    if (code === undefined) {
      fail(`${folderName}: contributes.views requires contributes.code`);
    }
    validateViews(manifest.id, views);
  }

  const commands = manifest.contributes.commands;
  if (commands !== undefined) {
    if (code === undefined) {
      fail(`${folderName}: contributes.commands requires contributes.code`);
    }
    validateCommands(manifest.id, commands);
  }

  if (
    languages === undefined &&
    themes === undefined &&
    languageServers === undefined &&
    fileIcons === undefined &&
    code === undefined
  ) {
    fail(`${folderName}: contributes must have a non-empty languages, themes, languageServers, fileIcons, or code entry`);
  }

  const files = [];
  for (const file of await listFiles(dir)) {
    const info = await stat(file.abs);
    if (info.size > MAX_FILE_SIZE) {
      fail(`${folderName}/${file.rel}: ${info.size} bytes exceeds the 1 MB limit`);
    }
    const bytes = await readFile(file.abs);
    if (bytes.length > MAX_FILE_SIZE) {
      fail(`${folderName}/${file.rel}: ${bytes.length} bytes exceeds the 1 MB limit`);
    }
    files.push({ path: file.rel, sha256: sha256(bytes), size: bytes.length });
  }
  files.sort((a, b) => {
    if (a.path === "extension.json") return -1;
    if (b.path === "extension.json") return 1;
    return compareStrings(a.path, b.path);
  });

  const kinds = kindsFor(manifest.contributes);

  const entry = { id: manifest.id, name: manifest.name, version: manifest.version };
  if (typeof manifest.description === "string") entry.description = manifest.description;
  if (typeof manifest.publisher === "string") entry.publisher = manifest.publisher;
  if (typeof manifest.baton === "string") entry.baton = manifest.baton;
  if (typeof manifest.license === "string") entry.license = manifest.license;
  if (typeof manifest.author === "string") entry.author = manifest.author;
  if (typeof manifest.homepage === "string") entry.homepage = manifest.homepage;
  entry.kinds = kinds;
  entry.keywords = keywordsFor(languages, themes, languageServers, fileIcons, views, commands);
  entry.files = files;
  return entry;
}

async function main() {
  let entries;
  try {
    entries = await readdir(EXTENSIONS_DIR, { withFileTypes: true });
  } catch {
    fail(`no extensions folder at ${path.relative(ROOT, EXTENSIONS_DIR) || "."}`);
  }

  const folders = entries
    .filter((entry) => entry.isDirectory())
    .map((entry) => entry.name)
    .sort(compareStrings);

  const extensions = [];
  for (const folder of folders) extensions.push(await loadExtension(folder));
  extensions.sort((a, b) => compareStrings(a.id, b.id));

  await writeFile(INDEX_PATH, `${JSON.stringify({ version: 1, extensions }, null, 2)}\n`);
  console.log(`build-extension-index: wrote ${extensions.length} extension(s) to extensions/index.json`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main().catch((error) => {
    console.error(`build-extension-index: ${error.message}`);
    process.exit(1);
  });
}
