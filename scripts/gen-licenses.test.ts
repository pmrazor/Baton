import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import {
  buildNativeLicenses,
  findLicenseFiles,
  formatAuthors,
  normalizeRepo,
  normalizeText,
  parseSpdxIds,
} from "./gen-licenses.mjs";

function withTempDir(fn: (dir: string) => void) {
  const dir = mkdtempSync(join(tmpdir(), "baton-gen-licenses-"));
  try {
    fn(dir);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

describe("gen-licenses helpers", () => {
  it("normalizes line endings and trailing blanks", () => {
    expect(normalizeText("\r\nline 1   \r\nline 2\t\rline 3  \n\n")).toBe("line 1\nline 2\nline 3");
  });

  it("normalizes repository URLs for sibling matching", () => {
    expect(normalizeRepo("https://github.com/Foo/Bar.git/")).toBe("https://github.com/foo/bar");
    expect(normalizeRepo("HTTPS://GitHub.com/foo/bar/")).toBe("https://github.com/foo/bar");
    expect(normalizeRepo("")).toBeNull();
    expect(normalizeRepo(null)).toBeNull();
  });

  it("parses SPDX identifiers from compound expressions", () => {
    expect(parseSpdxIds("MIT OR Apache-2.0")).toEqual(["MIT", "Apache-2.0"]);
    expect(parseSpdxIds("Zlib OR Apache-2.0 OR MIT")).toEqual(["Zlib", "Apache-2.0", "MIT"]);
    expect(parseSpdxIds("MIT/Apache-2.0")).toEqual(["MIT", "Apache-2.0"]);
    expect(parseSpdxIds("(Apache-2.0 WITH LLVM-exception) OR MIT")).toEqual(["Apache-2.0", "MIT"]);
  });

  it("formats authors without email addresses and falls back to crate name", () => {
    expect(formatAuthors(["Alice <alice@example.com>", "Bob"], "demo")).toBe("Alice, Bob");
    expect(formatAuthors([], "demo")).toBe("The demo authors");
    expect(formatAuthors([" <only@email> "], "demo")).toBe("The demo authors");
  });

  it("finds top-level, LICENSES/, and license_file entries", () => {
    withTempDir((dir) => {
      const manifest = join(dir, "Cargo.toml");
      writeFileSync(manifest, "");
      writeFileSync(join(dir, "LICENSE-MIT"), "mit");
      writeFileSync(join(dir, "NOTICE"), "notice");
      writeFileSync(join(dir, "README.md"), "readme");
      writeFileSync(join(dir, "custom.txt"), "custom");
      mkdirSync(join(dir, "LICENSES"));
      writeFileSync(join(dir, "LICENSES", "Apache-2.0.txt"), "apache");
      mkdirSync(join(dir, "LICENSE-DIR")); // directory should be ignored

      const found = findLicenseFiles(manifest, "custom.txt");
      expect(found.map((f) => f.slice(dir.length + 1).replaceAll("\\", "/"))).toEqual([
        "LICENSE-MIT",
        "LICENSES/Apache-2.0.txt",
        "NOTICE",
        "custom.txt",
      ]);
    });
  });

  it("resolves own files, same-repo fallback, standard fallback, and deduplicates texts", () => {
    withTempDir((dir) => {
      const stdDir = join(dir, "std");
      const ownDir = join(dir, "own");
      const siblingDir = join(dir, "sibling");
      const stdPkgDir = join(dir, "stdpkg");
      const noneDir = join(dir, "nonepkg");
      for (const d of [stdDir, ownDir, siblingDir, stdPkgDir, noneDir]) mkdirSync(d);

      writeFileSync(join(stdDir, "MIT.txt"), "MIT body\r\n");
      writeFileSync(join(ownDir, "LICENSE"), "Shared MIT text  \n");
      writeFileSync(join(ownDir, "Cargo.toml"), "");
      writeFileSync(join(siblingDir, "Cargo.toml"), "");
      writeFileSync(join(stdPkgDir, "Cargo.toml"), "");
      writeFileSync(join(noneDir, "Cargo.toml"), "");

      const result = buildNativeLicenses(
        [
          {
            name: "alpha",
            version: "1.0.0",
            license: "MIT",
            repository: "https://github.com/org/repo.git",
            manifest_path: join(ownDir, "Cargo.toml"),
            license_file: null,
            authors: [],
          },
          {
            name: "beta",
            version: "1.0.0",
            license: "MIT",
            repository: "https://github.com/org/repo",
            manifest_path: join(siblingDir, "Cargo.toml"),
            license_file: null,
            authors: [],
          },
          {
            name: "gamma",
            version: "1.0.0",
            license: "MIT",
            repository: null,
            manifest_path: join(stdPkgDir, "Cargo.toml"),
            license_file: null,
            authors: ["Jane Doe <jane@example.com>"],
          },
          {
            name: "delta",
            version: "1.0.0",
            license: "BSD-3-Clause",
            repository: null,
            manifest_path: join(noneDir, "Cargo.toml"),
            license_file: null,
            authors: [],
          },
        ],
        stdDir,
      );

      expect(result.counts).toEqual({ own: 1, sameRepo: 1, standard: 1, none: 1 });
      expect(result.texts).toEqual(["Shared MIT text", "Copyright (c) Jane Doe\n\nMIT body"]);
      const byName = new Map(result.packages.map((p) => [p.name, p.texts]));
      expect(byName.get("alpha")).toEqual([0]);
      expect(byName.get("beta")).toEqual([0]);
      expect(byName.get("gamma")).toEqual([1]);
      expect(byName.get("delta")).toEqual([]);
      expect(result.missing).toEqual(["delta 1.0.0 (BSD-3-Clause)"]);
    });
  });
});
