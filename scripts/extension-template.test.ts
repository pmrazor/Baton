import { spawnSync } from "node:child_process";
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterAll, beforeAll, describe, expect, it } from "vitest";

const root = fileURLToPath(new URL("..", import.meta.url));
const ext = join(root, "native", "crates", "ext");
const types = join(ext, "types", "baton.d.ts");
const mainJs = readFileSync(join(ext, "template", "main.js"), "utf8");
const guide = readFileSync(join(ext, "GUIDE.md"), "utf8");

let temp = "";
beforeAll(() => {
  temp = mkdtempSync(join(tmpdir(), "baton-extension-template-"));
});
afterAll(() => rmSync(temp, { recursive: true, force: true }));

/** Checks scripts as an author's editor does, with the example's own `jsconfig.json`; gives the errors. */
function check(name: string, scripts: Record<string, string>, ...options: string[]): string[] {
  const dir = join(temp, name);
  mkdirSync(dir);
  cpSync(join(ext, "template", "jsconfig.json"), join(dir, "jsconfig.json"));
  cpSync(types, join(dir, "baton.d.ts"));
  for (const [file, text] of Object.entries(scripts)) writeFileSync(join(dir, file), text);
  // TypeScript 7 has no stable API for programs; its command line does the same.
  const tsc = join(root, "node_modules", "typescript", "bin", "tsc");
  const args = [tsc, "-p", "jsconfig.json", "--noEmit", "--pretty", "false", ...options];
  const run = spawnSync(process.execPath, args, { cwd: dir, encoding: "utf8" });
  if (run.error) throw run.error;
  const errors = run.stdout.split(/\r?\n/).filter((line) => /error TS\d+/.test(line));
  expect(run.status === 0, run.stdout + run.stderr).toBe(errors.length === 0);
  return errors;
}

/** The example with one thing changed. */
function changed(from: string, to: string): string {
  expect(mainJs.split(from).length, from).toBeGreaterThan(1);
  return mainJs.replace(from, to);
}

describe("the starter example of an extension", () => {
  it("has no type errors", () => {
    expect(check("plain", { "main.js": mainJs })).toEqual([]);
    expect(check("strict", { "main.js": mainJs }, "--strict")).toEqual([]);
  }, 60_000);

  it("shows mistakes", () => {
    const wrong = {
      "row.js": changed("title: note.text,", "titel: note.text,"),
      "tone.js": changed('"accent" : "normal"', '"red" : "normal"'),
      "body.js": changed('type: "list"', 'type: "table"'),
      "method.js": changed("baton.ui.toast", "baton.ui.tost"),
      "node.js": 'require("fs");',
      "dom.js": "document.title;",
      "fetch.js": 'fetch("https://example.com");',
    };
    const errors = check("wrong", Object.fromEntries(Object.entries(wrong).map(([file, text]) => [file, `${text}\nexport {};\n`])));
    for (const file of Object.keys(wrong)) expect(errors.filter((line) => line.startsWith(file)), file).not.toEqual([]);
  }, 60_000);
});

describe("GUIDE.md", () => {
  const blocks = (language: string) =>
    [...guide.matchAll(/^```(\w+)\r?\n([\s\S]*?)^```/gm)].filter((block) => block[1] === language).map((block) => block[2]);

  it("has examples without type errors", () => {
    const js = blocks("js").map((text, i) => [`example-${i}.js`, `${text}\nexport {};\n`]);
    expect(js.length).toBeGreaterThan(5);
    expect(check("guide", Object.fromEntries(js))).toEqual([]);
  }, 60_000);

  it("has valid JSON", () => {
    expect(blocks("json").length).toBeGreaterThan(0);
    for (const text of blocks("json")) JSON.parse(text);
  });

  it("lists the icons there are", () => {
    const declared = [...readFileSync(types, "utf8").matchAll(/^ {2}\| "([^"]+)"$/gm)].map((match) => match[1]);
    const listed = guide.slice(guide.indexOf("## 아이콘 이름")).match(/`[a-z0-9-]+`/g)?.map((name) => name.slice(1, -1));
    expect(listed).toEqual(declared);
  });
});
