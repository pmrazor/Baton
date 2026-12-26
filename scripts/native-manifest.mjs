#!/usr/bin/env node
// Writes the updater manifest (latest.json) of a native release from the .sig files of its updatable files.
// Format and platform keys are those of cargo-packager-updater 0.2.3: `<os>-<arch>` with os
// `macos`/`windows`/`linux`, and a `format` in every entry. The manifest of the shipping edition is also read
// by the updater of the Tauri app it replaces, which calls macOS `darwin` and ignores `format`.
// Node ESM with no dependencies.
//
//   node scripts/native-manifest.mjs --edition shipping --version 0.3.0 --signatures <dir> --out latest.json
//     [--repo owner/name] [--notes-file <release notes.md>] [--allow-missing macos-aarch64,linux-x86_64]

import { readdir, readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";

/**
 * The release tag and the updatable file of each platform; scripts/native-collect.sh gives the files these
 * names. `alias` is a second key for the same file.
 */
export const EDITIONS = {
  preview: {
    tag: (version) => `native-v${version}`,
    platforms: {
      "macos-aarch64": { format: "app", file: (version) => `Baton-Preview_${version}_aarch64.app.tar.gz` },
      "windows-x86_64": { format: "nsis", file: (version) => `Baton-Preview_${version}_x64-setup.exe` },
      "linux-x86_64": { format: "appimage", file: (version) => `Baton-Preview_${version}_x86_64.AppImage` },
    },
  },
  shipping: {
    tag: (version) => `v${version}`,
    platforms: {
      "macos-aarch64": { format: "app", file: () => "Baton_aarch64.app.tar.gz", alias: "darwin-aarch64" },
      "windows-x86_64": { format: "nsis", file: (version) => `Baton_${version}_x64-setup.exe` },
      // No `-deb` or `-rpm` keys: the Tauri app only links to the release page for those installs.
      "linux-x86_64": { format: "appimage", file: (version) => `Baton_${version}_amd64.AppImage` },
    },
  },
};

const VERSION_RE = /^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$/;

/** The text the apps show with an update, as plain text: the release notes up to their first `##` heading. */
export function appNotes(markdown) {
  return markdown.replace(/\r\n/g, "\n").split(/^## /m)[0].replace(/\*\*|`/g, "").trim();
}

/**
 * `signatures` maps .sig file names to their contents. Throws when a platform has no signature,
 * unless it is listed in `allowMissing`.
 */
export function buildManifest({
  edition,
  version,
  signatures,
  repo = "Baton-IDE/Baton",
  notes = "",
  pubDate = new Date(),
  allowMissing = [],
}) {
  if (!Object.hasOwn(EDITIONS, edition ?? "")) throw new Error(`unknown edition: ${edition}`);
  const { tag, platforms: expected } = EDITIONS[edition];
  if (!VERSION_RE.test(version ?? "")) throw new Error(`invalid version: ${version}`);
  const unknown = allowMissing.filter((key) => !Object.hasOwn(expected, key));
  if (unknown.length) throw new Error(`unknown platform: ${unknown.join(", ")}`);

  const platforms = {};
  const missing = [];
  for (const [key, { format, file, alias }] of Object.entries(expected)) {
    const name = file(version);
    const signature = signatures[`${name}.sig`]?.trim();
    if (!signature) {
      if (!allowMissing.includes(key)) missing.push(`${key} (${name}.sig)`);
      continue;
    }
    // A .sig file is a minisign signature, base64 encoded once more.
    if (!Buffer.from(signature, "base64").toString("utf8").startsWith("untrusted comment:")) {
      throw new Error(`${name}.sig is not a signature`);
    }
    const url = `https://github.com/${repo}/releases/download/${tag(version)}/${name}`;
    if (alias) platforms[alias] = { signature, url, format };
    platforms[key] = { signature, url, format };
  }
  if (missing.length) throw new Error(`missing platforms: ${missing.join(", ")}`);
  if (!Object.keys(platforms).length) throw new Error("no platform has a signature");

  return { version, notes, pub_date: pubDate.toISOString(), platforms };
}

async function main() {
  const { values } = parseArgs({
    options: {
      edition: { type: "string" },
      version: { type: "string" },
      signatures: { type: "string" },
      out: { type: "string", default: "latest.json" },
      repo: { type: "string" },
      "notes-file": { type: "string" },
      "allow-missing": { type: "string", default: "" },
    },
  });
  if (!values.edition || !values.version || !values.signatures) {
    throw new Error("--edition, --version and --signatures are required");
  }

  const signatures = {};
  for (const name of await readdir(values.signatures)) {
    if (name.endsWith(".sig")) signatures[name] = await readFile(path.join(values.signatures, name), "utf8");
  }
  const notesFile = values["notes-file"];
  const manifest = buildManifest({
    edition: values.edition,
    version: values.version,
    signatures,
    repo: values.repo,
    notes: notesFile && appNotes(await readFile(notesFile, "utf8")),
    allowMissing: values["allow-missing"].split(",").map((key) => key.trim()).filter(Boolean),
  });
  await writeFile(values.out, `${JSON.stringify(manifest, null, 2)}\n`);
  console.log(`${values.out}: ${manifest.version} for ${Object.keys(manifest.platforms).join(", ")}`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main().catch((error) => {
    console.error(`native-manifest: ${error.message}`);
    process.exit(1);
  });
}
