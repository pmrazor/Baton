import { describe, expect, it } from "vitest";
import { keywordsFor, validateLanguageServer } from "./build-extension-index.mjs";

const GOOD_HASH = "a".repeat(64);

const baseServer = () => ({
  id: "rust-analyzer",
  name: "rust-analyzer",
  languages: [{ id: "rust", extensions: [".rs"] }],
  rootMarkers: ["Cargo.toml"],
  command: { program: "rust-analyzer", args: [] },
});

describe("build-extension-index languageServers", () => {
  it("accepts valid download, npm, go, and system-only specs", () => {
    expect(() =>
      validateLanguageServer("lang-rust", 0, {
        ...baseServer(),
        install: {
          download: {
            version: "2026-04-06",
            targets: {
              "macos-aarch64": {
                url: "https://example.com/ra.gz",
                sha256: GOOD_HASH,
                size: 1024,
                archive: "gz",
                bin: "rust-analyzer",
              },
            },
          },
        },
      }),
    ).not.toThrow();

    expect(() =>
      validateLanguageServer("lang-ts", 0, {
        ...baseServer(),
        id: "ts-ls",
        install: {
          npm: {
            packages: { "@scope/ts-ls": "4.3.3-beta.1", typescript: "5.8.3" },
            bin: "typescript-language-server",
          },
        },
      }),
    ).not.toThrow();

    expect(() =>
      validateLanguageServer("lang-go", 0, {
        ...baseServer(),
        id: "gopls",
        install: {
          go: { module: "golang.org/x/tools/gopls", version: "v0.18.1", bin: "gopls" },
        },
      }),
    ).not.toThrow();

    expect(() => validateLanguageServer("lang-sys", 0, baseServer())).not.toThrow();
  });

  it("rejects invalid pins, non-https URLs, bad sha256, unknown platforms, and unsafe paths", () => {
    const badCases = [
      { ...baseServer(), id: "BadId" },
      { ...baseServer(), command: { program: "/usr/bin/rust-analyzer" } },
      { ...baseServer(), command: { program: "-flag" } },
      { ...baseServer(), languages: [{ id: "rust", extensions: ["rs"] }] },
      {
        ...baseServer(),
        install: { npm: { packages: { typescript: "^5.8.3" }, bin: "tsc" } },
      },
      {
        ...baseServer(),
        install: { npm: { packages: { typescript: "latest" }, bin: "tsc" } },
      },
      {
        ...baseServer(),
        install: { go: { module: "golang.org/x/tools/gopls", version: "0.18.1", bin: "gopls" } },
      },
      {
        ...baseServer(),
        install: { go: { module: "-bad/mod", version: "v0.18.1", bin: "gopls" } },
      },
      {
        ...baseServer(),
        install: {
          download: {
            version: "1.0.0",
            targets: {
              "macos-aarch64": {
                url: "http://example.com/ra.gz",
                sha256: GOOD_HASH,
                size: 10,
                archive: "gz",
                bin: "ra",
              },
            },
          },
        },
      },
      {
        ...baseServer(),
        install: {
          download: {
            version: "1.0.0",
            targets: {
              "freebsd-x86_64": {
                url: "https://example.com/ra.gz",
                sha256: GOOD_HASH,
                size: 10,
                archive: "gz",
                bin: "ra",
              },
            },
          },
        },
      },
      {
        ...baseServer(),
        install: {
          download: {
            version: "1.0.0",
            targets: {
              "macos-aarch64": {
                url: "https://example.com/ra.gz",
                sha256: "deadbeef",
                size: 10,
                archive: "gz",
                bin: "ra",
              },
            },
          },
        },
      },
      {
        ...baseServer(),
        install: {
          download: {
            version: "1.0.0",
            targets: {
              "macos-aarch64": {
                url: "https://example.com/ra.gz",
                sha256: GOOD_HASH,
                size: 10,
                archive: "gz",
                bin: "../escape",
              },
            },
          },
        },
      },
    ];
    for (const spec of badCases) {
      expect(() => validateLanguageServer("ext", 0, spec)).toThrow();
    }
  });

  it("includes languageServer ids, names, language ids, extensions, and filenames in keywords", () => {
    const kw = keywordsFor(undefined, undefined, [
      {
        id: "ts-ls",
        name: "TypeScript Language Server",
        languages: [
          { id: "typescript", extensions: [".ts", ".tsx"], filenames: ["tsconfig.json"] },
        ],
      },
    ]);
    expect(kw).toEqual(["ts-ls", "TypeScript Language Server", "typescript", ".ts", ".tsx", "tsconfig.json"]);
  });
});
