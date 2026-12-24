import { describe, expect, it } from "vitest";
import { buildManifest, PLATFORMS } from "./native-manifest.mjs";

const signature = (file: string) => Buffer.from(`untrusted comment: test\n${file}\n`).toString("base64");

function signatures(version: string, keys = Object.keys(PLATFORMS)) {
  return Object.fromEntries(
    keys.map((key) => {
      const file = PLATFORMS[key as keyof typeof PLATFORMS].file(version);
      return [`${file}.sig`, `${signature(file)}\n`];
    }),
  );
}

describe("buildManifest", () => {
  it("lists every platform with the keys the updater asks for", () => {
    const manifest = buildManifest({
      version: "0.1.0",
      signatures: signatures("0.1.0"),
      pubDate: new Date("2026-12-24T00:00:00Z"),
    });
    expect(manifest.version).toBe("0.1.0");
    expect(manifest.pub_date).toBe("2026-12-24T00:00:00.000Z");
    expect(Object.keys(manifest.platforms)).toEqual(["macos-aarch64", "windows-x86_64", "linux-x86_64"]);
    expect(manifest.platforms["windows-x86_64"]).toEqual({
      signature: signature("Baton-Preview_0.1.0_x64-setup.exe"),
      url: "https://github.com/pmrazor/Baton/releases/download/native-v0.1.0/Baton-Preview_0.1.0_x64-setup.exe",
      format: "nsis",
    });
    expect(manifest.platforms["macos-aarch64"].format).toBe("app");
    expect(manifest.platforms["linux-x86_64"].format).toBe("appimage");
  });

  it("fails when a platform is missing", () => {
    const some = signatures("0.1.0", ["windows-x86_64", "linux-x86_64"]);
    expect(() => buildManifest({ version: "0.1.0", signatures: some })).toThrow("missing platforms: macos-aarch64");
  });

  it("leaves out a platform that may be missing", () => {
    const some = signatures("0.1.0", ["windows-x86_64"]);
    const manifest = buildManifest({
      version: "0.1.0",
      signatures: some,
      allowMissing: ["macos-aarch64", "linux-x86_64"],
    });
    expect(Object.keys(manifest.platforms)).toEqual(["windows-x86_64"]);
  });

  it("does not take the signatures of another version", () => {
    expect(() => buildManifest({ version: "0.2.0", signatures: signatures("0.1.0") })).toThrow("missing platforms");
  });

  it("refuses an empty release, unknown platforms, broken signatures and versions", () => {
    const all = Object.keys(PLATFORMS);
    expect(() => buildManifest({ version: "0.1.0", signatures: {}, allowMissing: all })).toThrow("no platform");
    expect(() => buildManifest({ version: "0.1.0", signatures: {}, allowMissing: ["darwin-aarch64"] })).toThrow(
      "unknown platform",
    );
    const broken = { ...signatures("0.1.0"), "Baton-Preview_0.1.0_x64-setup.exe.sig": "not a signature" };
    expect(() => buildManifest({ version: "0.1.0", signatures: broken })).toThrow("not a signature");
    expect(() => buildManifest({ version: "v0.1.0", signatures: {} })).toThrow("invalid version");
  });
});
