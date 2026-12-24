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
import { readFileSync, writeFileSync, existsSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("..", import.meta.url));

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

// `cargo metadata` can't leave out dev and build dependencies (nor their features); `cargo tree` can.
function nativePackages(meta) {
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
  return cargoPackages(meta).filter((p) => shipped.has(`${p.name}@${p.version}`));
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

const fonts = [
  font("Pretendard", "SIL Open Font License 1.1", "node_modules/pretendard/dist/LICENSE.txt"),
  font("JetBrains Mono", "SIL Open Font License 1.1", "node_modules/@fontsource-variable/jetbrains-mono/LICENSE"),
  font("D2Coding", "SIL Open Font License 1.1", "src/assets/fonts/D2Coding-LICENSE.txt"),
];

function write(file, data) {
  writeFileSync(join(root, file), JSON.stringify(data, null, 1) + "\n");
  console.log(`${file}: ${data.fonts.length} fonts, ${data.packages.length} packages`);
}

const byName = (a, b) => a.name.localeCompare(b.name);

const tauri = cargoPackages(cargoMetadata("src-tauri/Cargo.toml"));
write("src/assets/licenses.json", { fonts, packages: [...tauri, ...npmPackages()].sort(byName) });

const native = cargoMetadata("native/Cargo.toml", "--locked");
const iconCrate = native.packages.find((p) => p.name === "gpui-kit-assets");
write("native/assets/licenses.json", {
  fonts: [
    font("Pretendard", "SIL Open Font License 1.1", "native/assets/fonts/Pretendard-LICENSE.txt"),
    // Together they are Baton Mono (scripts/build-mono-font.py).
    font("JetBrains Mono", "SIL Open Font License 1.1", "native/assets/fonts/JetBrainsMono-LICENSE.txt"),
    font("D2Coding", "SIL Open Font License 1.1", "native/assets/fonts/D2Coding-LICENSE.txt"),
  ],
  icons: [notice("Lucide", "ISC, MIT", join(dirname(iconCrate.manifest_path), "LICENSE-LUCIDE"))],
  packages: nativePackages(native).sort(byName),
});
