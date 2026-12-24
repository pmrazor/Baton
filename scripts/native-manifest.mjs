#!/usr/bin/env node
// Writes the updater manifest (latest.json) of a Baton Preview release from the .sig files of its
// updatable files. Format and platform keys are those of cargo-packager-updater 0.2.3: `<os>-<arch>`
// with os `macos`/`windows`/`linux` (not Tauri's `darwin`). Node ESM with no dependencies.
//
//   node scripts/native-manifest.mjs --version 0.1.0 --signatures <dir> --out latest.json
//     [--repo owner/name] [--notes <text>] [--allow-missing macos-aarch64,linux-x86_64]

import { readdir, readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";

/** The updatable file of each platform; scripts/native-collect.sh gives the files these names. */
export const PLATFORMS = {
  "macos-aarch64": { format: "app", file: (version) => `Baton-Preview_${version}_aarch64.app.tar.gz` },
  "windows-x86_64": { format: "nsis", file: (version) => `Baton-Preview_${version}_x64-setup.exe` },
  "linux-x86_64": { format: "appimage", file: (version) => `Baton-Preview_${version}_x86_64.AppImage` },
};

const VERSION_RE = /^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$/;

/**
 * `signatures` maps .sig file names to their contents. Throws when a platform has no signature,
 * unless it is listed in `allowMissing`.
 */
export function buildManifest({
  version,
  signatures,
  repo = "pmrazor/Baton",
  notes = "",
  pubDate = new Date(),
  allowMissing = [],
}) {
  if (!VERSION_RE.test(version ?? "")) throw new Error(`invalid version: ${version}`);
  const unknown = allowMissing.filter((key) => !Object.hasOwn(PLATFORMS, key));
  if (unknown.length) throw new Error(`unknown platform: ${unknown.join(", ")}`);

  const platforms = {};
  const missing = [];
  for (const [key, { format, file }] of Object.entries(PLATFORMS)) {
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
    const url = `https://github.com/${repo}/releases/download/native-v${version}/${name}`;
    platforms[key] = { signature, url, format };
  }
  if (missing.length) throw new Error(`missing platforms: ${missing.join(", ")}`);
  if (!Object.keys(platforms).length) throw new Error("no platform has a signature");

  return { version, notes, pub_date: pubDate.toISOString(), platforms };
}

async function main() {
  const { values } = parseArgs({
    options: {
      version: { type: "string" },
      signatures: { type: "string" },
      out: { type: "string", default: "latest.json" },
      repo: { type: "string" },
      notes: { type: "string" },
      "allow-missing": { type: "string", default: "" },
    },
  });
  if (!values.version || !values.signatures) throw new Error("--version and --signatures are required");

  const signatures = {};
  for (const name of await readdir(values.signatures)) {
    if (name.endsWith(".sig")) signatures[name] = await readFile(path.join(values.signatures, name), "utf8");
  }
  const manifest = buildManifest({
    version: values.version,
    signatures,
    repo: values.repo,
    notes: values.notes,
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
