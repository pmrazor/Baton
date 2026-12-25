#!/usr/bin/env node
// Prepares `cargo packager` for the shipping edition, "Baton" (`cargo build --release --features shipping`).
// Everything comes from `[package.metadata.packager]` in native/Cargo.toml, which describes Baton Preview; only
// what makes it the app that replaces the Tauri app is changed here. Node ESM with no dependencies.
//
//   node scripts/native-packager-config.mjs [--out-dir <dir>]
//   cargo packager --config <printed path> --formats app,dmg
//
// Writes config.json, main.desktop and a copy of target/release/baton-native called `baton` into the out dir
// (default: <cargo target dir>/release/shipping), where the packages end up too. Prints the path of config.json.

import { execFileSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";

const NATIVE = path.join(path.dirname(fileURLToPath(import.meta.url)), "..", "native");

/** Who the Tauri app is: installers, the updater and Windows' registry find the installed app by these. */
export const SHIPPING = {
  productName: "Baton",
  identifier: "app.baton.desktop",
  binary: "baton",
  debPackage: "baton",
  longDescription: "Chat, files, Git and terminals for your coding agents in one window.",
};

/** The desktop file of the preview, for the window of the shipping edition (`StartupWMClass` is its app id). */
export function shippingDesktop(template, previewIdentifier) {
  const line = `StartupWMClass=${previewIdentifier}`;
  if (!template.split(/\r?\n/).includes(line)) throw new Error(`the desktop file has no line ${line}`);
  return template.replace(line, `StartupWMClass=${SHIPPING.identifier}`);
}

/**
 * The config for `cargo packager --config`. `pkg` is baton-native in the output of `cargo metadata`; a config
 * file gets no defaults from Cargo.toml, so the version, the description and absolute paths are filled in here.
 */
export function shippingConfig(pkg, { nativeDir, outDir, binary, desktopTemplate, preinstallSection }) {
  const base = pkg.metadata?.packager;
  if (!base) throw new Error("native/Cargo.toml has no [package.metadata.packager]");
  const absolute = (file) => path.resolve(nativeDir, file);
  return {
    ...base,
    name: pkg.name,
    version: pkg.version,
    description: pkg.description,
    productName: SHIPPING.productName,
    identifier: SHIPPING.identifier,
    longDescription: SHIPPING.longDescription,
    binaries: [{ path: binary, main: true }],
    outDir,
    icons: base.icons.map(absolute),
    nsis: { ...base.nsis, installerIcon: absolute(base.nsis.installerIcon), preinstallSection },
    deb: { ...base.deb, packageName: SHIPPING.debPackage, desktopTemplate },
  };
}

function main() {
  const { values } = parseArgs({ options: { "out-dir": { type: "string" } } });
  const metadata = JSON.parse(
    execFileSync(
      "cargo",
      ["metadata", "--no-deps", "--format-version", "1", "--manifest-path", path.join(NATIVE, "Cargo.toml")],
      { encoding: "utf8", maxBuffer: 64 * 1024 * 1024 },
    ),
  );
  const pkg = metadata.packages.find((p) => p.name === "baton-native");
  const release = path.join(metadata.target_directory, "release");
  const outDir = path.resolve(values["out-dir"] ?? path.join(release, "shipping"));
  const exe = process.platform === "win32" ? ".exe" : "";
  const built = path.join(release, `baton-native${exe}`);
  if (!existsSync(built)) throw new Error(`${built} is missing: cargo build --release --locked --features shipping`);

  mkdirSync(path.join(outDir, "bin"), { recursive: true });
  const binary = path.join(outDir, "bin", `${SHIPPING.binary}${exe}`);
  copyFileSync(built, binary);

  const packager = pkg.metadata.packager;
  const desktopTemplate = path.join(outDir, "main.desktop");
  const preview = readFileSync(path.resolve(NATIVE, packager.deb.desktopTemplate), "utf8");
  writeFileSync(desktopTemplate, shippingDesktop(preview, packager.identifier));

  const config = shippingConfig(pkg, {
    nativeDir: NATIVE,
    outDir,
    binary,
    desktopTemplate,
    preinstallSection: readFileSync(path.join(NATIVE, "packaging", "shipping.nsh"), "utf8"),
  });
  // Not called packager.json: cargo-packager would also find that one by itself.
  const file = path.join(outDir, "config.json");
  writeFileSync(file, `${JSON.stringify(config, null, 2)}\n`);
  console.log(file);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    main();
  } catch (error) {
    console.error(`native-packager-config: ${error.message}`);
    process.exit(1);
  }
}
