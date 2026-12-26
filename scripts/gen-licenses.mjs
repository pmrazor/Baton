// Collect third-party license info for the apps' About screens. Run with
// `npm run licenses` after changing dependencies.
//
// src/assets/licenses.json (Tauri app):
// - Rust crates: every package `cargo metadata` resolves for the app.
// - npm packages: the production dependency tree (what ships in the bundle).
// - Fonts: full license texts (the OFL asks for them to travel with the font).
// native/assets/licenses.json (native app):
// - Rust crates: the normal dependencies on any OS it ships for.
// - Fonts and icons it bundles: full license texts.

import { execFileSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("..", import.meta.url));
const STANDARD_TEXTS_DIR = join(root, "scripts/license-texts");
const LICENSE_FILE_RE = /^(license|licence|copying|copyright|notice|unlicense)/i;

const cargo = (args) => execFileSync("cargo", args, { encoding: "utf8", maxBuffer: 64 * 1024 * 1024 });

const cargoMetadata = (manifest, ...args) =>
  JSON.parse(cargo(["metadata", "--format-version", "1", "--manifest-path", join(root, manifest), ...args]));

const isVendored = (p) => p.manifest_path.startsWith(join(root, "native/vendor/"));

const cargoPackages = (meta) =>
  meta.packages
    // Our own crates (workspace members and path dependencies) are not third-party; patched copies are.
    .filter((p) => !meta.workspace_members.includes(p.id) && (p.source !== null || isVendored(p)))
    .map((p) => ({
      name: p.name,
      version: p.version,
      license: p.license ?? (p.license_file ? "See license file" : "Unknown"),
      url: p.repository ?? `https://crates.io/crates/${p.name}`,
      source: "cargo",
    }));

const NATIVE_TARGETS = [
  "aarch64-apple-darwin",
  "x86_64-apple-darwin",
  "x86_64-pc-windows-msvc",
  "x86_64-unknown-linux-gnu",
];

const byNameVersion = (a, b) => a.name.localeCompare(b.name) || a.version.localeCompare(b.version);

/** Normalize line endings and strip trailing whitespace on every line and at the ends. */
export function normalizeText(text) {
  return text
    .replace(/\r\n?/g, "\n")
    .split("\n")
    .map((line) => line.replace(/[ \t]+$/g, ""))
    .join("\n")
    .trim();
}

/** Canonical key for matching sibling crates in the same repository. */
export function normalizeRepo(repo) {
  if (typeof repo !== "string" || !repo.trim()) return null;
  return repo.trim().replace(/\/+$/, "").replace(/\.git$/i, "").toLowerCase();
}

/** Extract unique SPDX identifiers from expressions like "MIT OR Apache-2.0" or "MIT/Apache-2.0". */
export function parseSpdxIds(expr) {
  if (typeof expr !== "string" || !expr.trim()) return [];
  const seen = new Set();
  const ids = [];
  for (const part of expr.split(/\b(?:OR|AND)\b|\s*\/\s*|[()]/i)) {
    const id = part.trim().replace(/\s+WITH\s+.+$/i, "").trim();
    if (id && !seen.has(id)) {
      seen.add(id);
      ids.push(id);
    }
  }
  return ids;
}

/** Strip email addresses from cargo metadata authors; fall back to "The <name> authors". */
export function formatAuthors(authors, name) {
  const cleaned = (Array.isArray(authors) ? authors : [])
    .map((author) => String(author).replace(/<[^>]*>/g, "").trim())
    .filter(Boolean);
  return cleaned.length > 0 ? cleaned.join(", ") : `The ${name} authors`;
}

/** Find top-level license/notice files, Cargo's license_file, and files inside top-level LICENSES/. */
export function findLicenseFiles(manifestPath, licenseFile) {
  const dir = dirname(manifestPath);
  const found = [];
  const addFile = (full) => {
    try {
      if (statSync(full).isFile() && !found.includes(full)) found.push(full);
    } catch {
      // Missing or unreadable optional path; ignore.
    }
  };
  if (licenseFile) addFile(join(dir, licenseFile));
  if (existsSync(dir)) {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      if (entry.isFile() && LICENSE_FILE_RE.test(entry.name)) {
        addFile(join(dir, entry.name));
      } else if (entry.isDirectory() && /^licenses$/i.test(entry.name)) {
        const sub = join(dir, entry.name);
        for (const subEntry of readdirSync(sub, { withFileTypes: true })) {
          if (subEntry.isFile()) addFile(join(sub, subEntry.name));
        }
      }
    }
  }
  return found.sort();
}

/** Build deduplicated native license texts and per-package index arrays. */
export function buildNativeLicenses(metaPackages, standardTextsDir = STANDARD_TEXTS_DIR) {
  const sorted = [...metaPackages].sort(byNameVersion);
  const textIndex = new Map();
  const texts = [];
  const addText = (raw) => {
    const text = normalizeText(raw);
    if (!text) return null;
    let idx = textIndex.get(text);
    if (idx === undefined) {
      idx = texts.length;
      textIndex.set(text, idx);
      texts.push(text);
    }
    return idx;
  };

  const standardCache = new Map();
  const readStandard = (id) => {
    if (standardCache.has(id)) return standardCache.get(id);
    const file = join(standardTextsDir, `${id}.txt`);
    const body = existsSync(file) ? normalizeText(readFileSync(file, "utf8")) : null;
    standardCache.set(id, body);
    return body;
  };

  const ownFiles = new Map();
  const repoFiles = new Map();
  for (const p of sorted) {
    const key = `${p.name}@${p.version}`;
    const files = findLicenseFiles(p.manifest_path, p.license_file);
    ownFiles.set(key, files);
    if (files.length > 0) {
      const repo = normalizeRepo(p.repository);
      if (repo) {
        let list = repoFiles.get(repo);
        if (!list) {
          list = [];
          repoFiles.set(repo, list);
        }
        for (const f of files) {
          if (!list.includes(f)) list.push(f);
        }
      }
    }
  }

  const counts = { own: 0, sameRepo: 0, standard: 0, none: 0 };
  const standardUsed = [];
  const missing = [];
  const packages = [];

  for (const p of sorted) {
    const key = `${p.name}@${p.version}`;
    const license = p.license ?? (p.license_file ? "See license file" : "Unknown");
    const url = p.repository ?? `https://crates.io/crates/${p.name}`;
    const files = ownFiles.get(key);
    const pkgTexts = [];
    const pushIdx = (idx) => {
      if (idx !== null && !pkgTexts.includes(idx)) pkgTexts.push(idx);
    };

    if (files.length > 0) {
      counts.own++;
      for (const f of files) pushIdx(addText(readFileSync(f, "utf8")));
    } else {
      const repo = normalizeRepo(p.repository);
      const siblingFiles = repo ? repoFiles.get(repo) : null;
      if (siblingFiles && siblingFiles.length > 0) {
        counts.sameRepo++;
        for (const f of siblingFiles) pushIdx(addText(readFileSync(f, "utf8")));
      } else {
        const holder = formatAuthors(p.authors, p.name);
        const ids = parseSpdxIds(p.license);
        let foundAny = false;
        for (const id of ids) {
          const body = readStandard(id);
          if (body) {
            foundAny = true;
            pushIdx(addText(`Copyright (c) ${holder}\n\n${body}`));
          }
        }
        if (foundAny) {
          counts.standard++;
          standardUsed.push(`${p.name} ${p.version} (${license})`);
        } else {
          counts.none++;
          missing.push(`${p.name} ${p.version} (${license})`);
        }
      }
    }

    packages.push({ name: p.name, version: p.version, license, url, source: "cargo", texts: pkgTexts });
  }

  return { texts, packages, counts, standardUsed, missing };
}

// `cargo metadata` can't leave out dev and build dependencies (nor their features); `cargo tree` can.
function nativeMetaPackages(meta) {
  const shipped = new Set();
  for (const target of NATIVE_TARGETS) {
    const tree = cargo([
      "tree", "--locked", "--manifest-path", join(root, "native/Cargo.toml"), "--workspace",
      "--edges", "normal", "--target", target, "--prefix", "none", "--format", "{p}",
    ]);
    for (const line of tree.split("\n")) {
      // "name v1.2.3", then "(proc-macro)", a path or "(*)".
      const [name, version] = line.split(" ");
      if (version) shipped.add(`${name}@${version.slice(1)}`);
    }
  }
  return meta.packages.filter(
    (p) =>
      !meta.workspace_members.includes(p.id) &&
      (p.source !== null || isVendored(p)) &&
      shipped.has(`${p.name}@${p.version}`),
  );
}

function npmPackages() {
  const tree = JSON.parse(
    execFileSync("npm", ["ls", "--package-lock-only", "--omit=dev", "--all", "--json"], {
      cwd: root,
      maxBuffer: 64 * 1024 * 1024,
    }),
  );
  const seen = new Map();
  const walk = (deps) => {
    for (const [name, info] of Object.entries(deps ?? {})) {
      const key = `${name}@${info.version}`;
      if (!info.version || seen.has(key)) continue;
      const pkgFile = join(root, "node_modules", name, "package.json");
      const pkg = existsSync(pkgFile) ? JSON.parse(readFileSync(pkgFile, "utf8")) : {};
      const repo = typeof pkg.repository === "string" ? pkg.repository : pkg.repository?.url;
      seen.set(key, {
        name,
        version: info.version,
        license: typeof pkg.license === "string" ? pkg.license : (pkg.license?.type ?? "Unknown"),
        url: (repo ?? `https://www.npmjs.com/package/${name}`).replace(/^git\+/, "").replace(/\.git$/, ""),
        source: "npm",
      });
      walk(info.dependencies);
    }
  };
  walk(tree.dependencies);
  return [...seen.values()];
}

const notice = (name, license, file) => ({ name, license, text: readFileSync(file, "utf8").trim() });
const font = (name, license, file) => notice(name, license, join(root, file));

function write(file, data) {
  const json = JSON.stringify(data, null, 1) + "\n";
  writeFileSync(join(root, file), json);
  const bytes = Buffer.byteLength(json, "utf8");
  const extra = data.texts ? `, ${data.texts.length} unique texts` : "";
  console.log(`${file}: ${data.fonts.length} fonts, ${data.packages.length} packages${extra} (${bytes} bytes)`);
  return bytes;
}

const byName = (a, b) => a.name.localeCompare(b.name);

function main() {
  const fonts = [
    font("Pretendard", "SIL Open Font License 1.1", "node_modules/pretendard/dist/LICENSE.txt"),
    font("JetBrains Mono", "SIL Open Font License 1.1", "node_modules/@fontsource-variable/jetbrains-mono/LICENSE"),
    font("D2Coding", "SIL Open Font License 1.1", "src/assets/fonts/D2Coding-LICENSE.txt"),
  ];

  const tauri = cargoPackages(cargoMetadata("src-tauri/Cargo.toml"));
  write("src/assets/licenses.json", { fonts, packages: [...tauri, ...npmPackages()].sort(byName) });

  const native = cargoMetadata("native/Cargo.toml", "--locked");
  const iconCrate = native.packages.find((p) => p.name === "gpui-kit-assets");
  const { texts, packages, counts, missing } = buildNativeLicenses(nativeMetaPackages(native));
  const nativeBytes = write("native/assets/licenses.json", {
    fonts: [
      font("Pretendard", "SIL Open Font License 1.1", "native/assets/fonts/Pretendard-LICENSE.txt"),
      // Together they are Baton Mono (scripts/build-mono-font.py).
      font("JetBrains Mono", "SIL Open Font License 1.1", "native/assets/fonts/JetBrainsMono-LICENSE.txt"),
      font("D2Coding", "SIL Open Font License 1.1", "native/assets/fonts/D2Coding-LICENSE.txt"),
    ],
    icons: [notice("Lucide", "ISC, MIT", join(dirname(iconCrate.manifest_path), "LICENSE-LUCIDE"))],
    texts,
    packages,
  });
  console.log(
    `native license sources: own files ${counts.own}, same repository ${counts.sameRepo}, standard text ${counts.standard}, none ${counts.none}`,
  );
  if (nativeBytes > 1.5 * 1024 * 1024) {
    console.warn(`WARNING: native/assets/licenses.json is ${(nativeBytes / (1024 * 1024)).toFixed(2)} MB (> 1.5 MB)`);
  }
  if (counts.none > 0) {
    console.error(`ERROR: ${counts.none} package(s) without license text:\n  ${missing.join("\n  ")}`);
    process.exit(1);
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
