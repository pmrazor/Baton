import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { appNotes, buildManifest, EDITIONS } from "./native-manifest.mjs";

type Edition = keyof typeof EDITIONS;

const signature = (file: string) => Buffer.from(`untrusted comment: test\n${file}\n`).toString("base64");

function signatures(edition: Edition, version: string, keys = Object.keys(EDITIONS[edition].platforms)) {
  const platforms: Record<string, { file: (version: string) => string }> = EDITIONS[edition].platforms;
  return Object.fromEntries(
    keys.map((key) => {
      const file = platforms[key].file(version);
      return [`${file}.sig`, `${signature(file)}\n`];
    }),
  );
}

describe("buildManifest for Baton Preview", () => {
  const edition = "preview";

  it("lists every platform with the keys the updater asks for", () => {
    const manifest = buildManifest({
      edition,
      version: "0.1.0",
      signatures: signatures(edition, "0.1.0"),
      pubDate: new Date("2026-12-24T00:00:00Z"),
    });
    expect(manifest.version).toBe("0.1.0");
    expect(manifest.pub_date).toBe("2026-12-24T00:00:00.000Z");
    expect(Object.keys(manifest.platforms)).toEqual(["macos-aarch64", "windows-x86_64", "linux-x86_64"]);
    expect(manifest.platforms["windows-x86_64"]).toEqual({
      signature: signature("Baton-Preview_0.1.0_x64-setup.exe"),
      url: "https://github.com/Baton-IDE/Baton/releases/download/native-v0.1.0/Baton-Preview_0.1.0_x64-setup.exe",
      format: "nsis",
    });
    expect(manifest.platforms["macos-aarch64"].format).toBe("app");
    expect(manifest.platforms["linux-x86_64"].format).toBe("appimage");
  });

  it("does not take the signatures of another version", () => {
    const old = signatures(edition, "0.1.0");
    expect(() => buildManifest({ edition, version: "0.2.0", signatures: old })).toThrow("missing platforms");
  });
});

describe("buildManifest for Baton", () => {
  const edition = "shipping";

  // src-tauri/src/lib.rs reads the same file with the updater of the Tauri app.
  it("writes the manifest that the Tauri app's updater is tested with", () => {
    const manifest = buildManifest({
      edition,
      version: "0.3.0",
      signatures: signatures(edition, "0.3.0"),
      notes: "새 버전이에요.",
      pubDate: new Date("2026-12-25T00:00:00Z"),
    });
    const fixture = readFileSync(new URL("./fixtures/native-shipping-latest.json", import.meta.url), "utf8");
    expect(`${JSON.stringify(manifest, null, 2)}\n`).toBe(fixture.replace(/\r\n/g, "\n"));
  });

  it("serves both updaters: one macOS file under two keys, and a format everywhere", () => {
    const { platforms } = buildManifest({ edition, version: "0.3.0", signatures: signatures(edition, "0.3.0") });
    expect(Object.keys(platforms)).toEqual(["darwin-aarch64", "macos-aarch64", "windows-x86_64", "linux-x86_64"]);
    expect(platforms["darwin-aarch64"]).toEqual(platforms["macos-aarch64"]);
    for (const { format } of Object.values(platforms)) expect(["app", "nsis", "appimage"]).toContain(format);
  });

  it("does not take the preview's files", () => {
    const preview = signatures("preview", "0.3.0");
    expect(() => buildManifest({ edition, version: "0.3.0", signatures: preview })).toThrow("missing platforms");
  });
});

describe.each(["preview", "shipping"] as const)("buildManifest (%s)", (edition) => {
  it("fails when a platform is missing", () => {
    const some = signatures(edition, "0.1.0", ["windows-x86_64", "linux-x86_64"]);
    expect(() => buildManifest({ edition, version: "0.1.0", signatures: some })).toThrow(
      "missing platforms: macos-aarch64",
    );
  });

  it("leaves out a platform that may be missing", () => {
    const manifest = buildManifest({
      edition,
      version: "0.1.0",
      signatures: signatures(edition, "0.1.0", ["windows-x86_64"]),
      allowMissing: ["macos-aarch64", "linux-x86_64"],
    });
    expect(Object.keys(manifest.platforms)).toEqual(["windows-x86_64"]);
  });

  it("refuses an empty release, unknown platforms, broken signatures and versions", () => {
    const { platforms } = EDITIONS[edition];
    const version = "0.1.0";
    expect(() =>
      buildManifest({ edition, version, signatures: {}, allowMissing: Object.keys(platforms) }),
    ).toThrow("no platform");
    expect(() => buildManifest({ edition, version, signatures: {}, allowMissing: ["linux-arm"] })).toThrow(
      "unknown platform",
    );
    const setup = `${platforms["windows-x86_64"].file(version)}.sig`;
    const broken = { ...signatures(edition, version), [setup]: "not a signature" };
    expect(() => buildManifest({ edition, version, signatures: broken })).toThrow("not a signature");
    expect(() => buildManifest({ edition, version: "v0.1.0", signatures: {} })).toThrow("invalid version");
  });
});

it("needs a known edition", () => {
  expect(() => buildManifest({ edition: "beta", version: "0.1.0", signatures: {} })).toThrow("unknown edition");
});

it("shows the release notes in the app up to the first heading, without markup", () => {
  expect(appNotes("**새** 앱이에요.\r\n\r\n- `a`\r\n\r\n## 설치 파일\r\n\r\n- b\r\n")).toBe("새 앱이에요.\n\n- a");
});
