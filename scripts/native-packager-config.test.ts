import path from "node:path";
import { describe, expect, it } from "vitest";
import { shippingConfig, shippingDesktop } from "./native-packager-config.mjs";

const pkg = {
  name: "baton-native",
  version: "0.3.0",
  description: "One workspace",
  metadata: {
    packager: {
      productName: "Baton Preview",
      identifier: "app.baton.native",
      publisher: "pmrazor",
      longDescription: "Preview of the native Baton app.",
      icons: ["../icons/icon.png"],
      macos: { signingIdentity: "-" },
      nsis: { installMode: "currentUser", installerIcon: "../icons/icon.ico" },
      deb: { packageName: "baton-preview", desktopTemplate: "packaging/main.desktop", depends: ["libc6"] },
    },
  },
};
const nativeDir = path.resolve("/repo/native");
const places = {
  nativeDir,
  outDir: "/out",
  binary: "/out/bin/baton",
  desktopTemplate: "/out/main.desktop",
  preinstallSection: "Section A\nSectionEnd\n",
};

describe("shippingConfig", () => {
  const config = shippingConfig(pkg, places);

  it("is the Tauri app to installers and the updater", () => {
    expect(config).toMatchObject({
      productName: "Baton",
      identifier: "app.baton.desktop",
      publisher: "pmrazor",
      binaries: [{ path: "/out/bin/baton", main: true }],
      deb: { packageName: "baton", desktopTemplate: "/out/main.desktop", depends: ["libc6"] },
    });
    expect(JSON.stringify(config)).not.toMatch(/preview|app\.baton\.native/i);
  });

  it("fills in what cargo-packager would take from Cargo.toml, with absolute paths", () => {
    expect(config).toMatchObject({ name: "baton-native", version: "0.3.0", description: "One workspace", outDir: "/out" });
    expect(config.icons).toEqual([path.resolve("/repo/icons/icon.png")]);
    expect(config.nsis).toEqual({
      installMode: "currentUser",
      installerIcon: path.resolve("/repo/icons/icon.ico"),
      preinstallSection: places.preinstallSection,
    });
    expect(config.macos).toEqual(pkg.metadata.packager.macos);
  });
});

describe("shippingDesktop", () => {
  it("only changes the window's app id", () => {
    const template = "Name={{name}}\nStartupWMClass=app.baton.native\n";
    expect(shippingDesktop(template, "app.baton.native")).toBe("Name={{name}}\nStartupWMClass=app.baton.desktop\n");
    expect(() => shippingDesktop("Name={{name}}\n", "app.baton.native")).toThrow("StartupWMClass");
  });
});
