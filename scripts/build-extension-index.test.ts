import { describe, expect, it } from "vitest";
import {
  keywordsFor,
  kindsFor,
  validateCodeSpec,
  validateCommands,
  validateFileIconsData,
  validateFileIconSvg,
  validateLanguageServer,
  validateViews,
} from "./build-extension-index.mjs";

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
                args: ["--flag={dir}/x", "{cache}/data"],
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
                bin: "ra",
                args: Array.from({ length: 65 }, () => "a"),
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
                bin: "ra",
                args: ["x".repeat(1025)],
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
                bin: "ra",
                args: ["bad\0arg"],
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

describe("build-extension-index fileIcons", () => {
  const safeSvg = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="url(#g)" d="M0 0h24v24H0z"/><use href="#g"/></svg>';

  it("accepts valid icons data with light overrides and local fragment refs", () => {
    expect(() =>
      validateFileIconsData(
        {
          icons: { file: safeSvg, rs: safeSvg, rsLight: safeSvg, folder: safeSvg, folderOpen: safeSvg },
          file: "file",
          folder: "folder",
          folderOpen: "folderOpen",
          fileNames: { "cargo.toml": "rs" },
          fileExtensions: { rs: "rs", "d.ts": "rs" },
          folderNames: { src: "folder" },
          folderNamesOpen: { src: "folderOpen" },
          light: {
            fileExtensions: { rs: "rsLight" },
          },
        },
        "icons-test",
      ),
    ).not.toThrow();
  });

  it("rejects unsafe SVGs and oversized SVGs", () => {
    const unsafe = [
      "",
      "<div>not svg</div>",
      '<svg><script>alert(1)</script></svg>',
      '<svg><image href="#x"/></svg>',
      '<svg><foreignObject/></svg>',
      '<!DOCTYPE svg><svg/>',
      '<!ENTITY x "y"><svg/>',
      '<svg><style>@import url(#a);</style></svg>',
      '<svg><path fill="url(https://evil.test/x)"/></svg>',
      '<svg><path fill="url(\'data:image/png;base64,AA\')"/></svg>',
      '<svg><use href="https://evil.test/x.svg#a"/></svg>',
      '<svg><use xlink:href="javascript:alert(1)"/></svg>',
      `<svg>${"a".repeat(65 * 1024)}</svg>`,
    ];
    for (const svg of unsafe) {
      expect(() => validateFileIconSvg(svg, "test")).toThrow();
    }
  });

  it("rejects missing icon refs, uppercase keys, and leading dots in fileExtensions", () => {
    const base = { icons: { ok: safeSvg } };
    expect(() => validateFileIconsData({ ...base, file: "missing" }, "t")).toThrow();
    expect(() => validateFileIconsData({ ...base, fileNames: { "Cargo.toml": "ok" } }, "t")).toThrow();
    expect(() => validateFileIconsData({ ...base, fileExtensions: { ".rs": "ok" } }, "t")).toThrow();
    expect(() => validateFileIconsData({ ...base, fileExtensions: { rs: "missing" } }, "t")).toThrow();
    expect(() => validateFileIconsData({ ...base, light: { folderNames: { SRC: "ok" } } }, "t")).toThrow();
  });

  it("adds icons and 아이콘 keywords for fileIcons", () => {
    const kw = keywordsFor(undefined, undefined, undefined, [{ id: "material", name: "Material Icons", path: "icons.json" }]);
    expect(kw).toEqual(["icons", "아이콘", "material", "Material Icons"]);
  });
});

describe("build-extension-index code extensions", () => {
  it("accepts valid code, views, and commands and lists their kinds", () => {
    expect(() => validateCodeSpec("todo-ext", { api: 1, main: "dist/main.js" })).not.toThrow();
    expect(() =>
      validateViews("todo-ext", [
        { id: "todos", title: "TODO", icon: "list-checks" },
        { id: "detail.1", title: "상세", place: "tab" },
      ]),
    ).not.toThrow();
    expect(() =>
      validateCommands("todo-ext", [
        { id: "todos.refresh", title: "새로고침" },
        { id: "todos_clear", title: "비우기" },
      ]),
    ).not.toThrow();

    expect(
      kindsFor({
        code: { api: 1, main: "main.js" },
        views: [{ id: "todos", title: "TODO" }],
        commands: [{ id: "todos.refresh", title: "새로고침" }],
      }),
    ).toEqual(["code", "commands", "views"]);
    expect(kindsFor({ code: { api: 1, main: "main.js" }, views: [] })).toEqual(["code"]);
  });

  it("rejects unsupported api, bad main paths, invalid or duplicate ids, bad places, and excess counts", () => {
    for (const bad of [{ api: 0, main: "main.js" }, { api: 2, main: "main.js" }, { api: 1, main: "../escape.js" }, { api: 1, main: "/abs.js" }, { api: 1 }]) {
      expect(() => validateCodeSpec("todo-ext", bad)).toThrow();
    }
    for (const badId of ["", "a/b", "한글", "a b", "a".repeat(65)]) {
      expect(() => validateViews("todo-ext", [{ id: badId, title: "x" }])).toThrow();
      expect(() => validateCommands("todo-ext", [{ id: badId, title: "x" }])).toThrow();
    }
    expect(() => validateViews("todo-ext", [{ id: "a", title: "1" }, { id: "a", title: "2" }])).toThrow();
    expect(() => validateCommands("todo-ext", [{ id: "a", title: "1" }, { id: "a", title: "2" }])).toThrow();
    expect(() => validateViews("todo-ext", [{ id: "a", title: "1", place: "panel" }])).toThrow();
    expect(() =>
      validateViews(
        "todo-ext",
        Array.from({ length: 17 }, (_, i) => ({ id: `v${i}`, title: `V${i}` })),
      ),
    ).toThrow();
    expect(() =>
      validateCommands(
        "todo-ext",
        Array.from({ length: 101 }, (_, i) => ({ id: `c${i}`, title: `C${i}` })),
      ),
    ).toThrow();
  });
});
