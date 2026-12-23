import { describe, expect, it } from "vitest";
import { MAX_RECENT_FOLDERS, addRecent, folderLabels, parseRecent, recentItems, recordRecent } from "./recentFolders";

describe("addRecent", () => {
  it("adds to the front and moves a known folder there", () => {
    expect(addRecent(["/a"], "/b")).toEqual(["/b", "/a"]);
    expect(addRecent(["/b", "/a"], "/a")).toEqual(["/a", "/b"]);
  });

  it("keeps the same array when the folder is already first", () => {
    const list = ["/a", "/b"];
    expect(addRecent(list, "/a")).toBe(list);
  });

  it("ignores trailing separators, and case only for Windows paths", () => {
    expect(addRecent(["/a/", "/b"], "/a")).toEqual(["/a", "/b"]);
    expect(addRecent(["C:\\Work\\App", "/x"], "c:/work/app/")).toEqual(["c:/work/app/", "/x"]);
    expect(addRecent(["\\\\Server\\Share"], "\\\\server\\share\\")).toEqual(["\\\\server\\share\\"]);
    expect(addRecent(["/App"], "/app")).toEqual(["/app", "/App"]);
  });

  it("keeps at most ten", () => {
    let list: string[] = [];
    for (let i = 0; i < 15; i++) list = addRecent(list, `/p${i}`);
    expect(list).toHaveLength(MAX_RECENT_FOLDERS);
    expect(list[0]).toBe("/p14");
    expect(list[9]).toBe("/p5");
  });
});

describe("recordRecent", () => {
  it("starts from the open folders when nothing is stored", () => {
    expect(recordRecent(null, ["/a", "/b", "/c"], "/b")).toEqual(["/b", "/c", "/a"]);
  });

  it("does not bring open folders back into a cleared list", () => {
    expect(recordRecent([], ["/a", "/b"], "/b")).toEqual(["/b"]);
  });

  it("changes nothing without a current folder", () => {
    expect(recordRecent(null, [], null)).toBeNull();
  });
});

describe("parseRecent", () => {
  it("reads stored lists leniently", () => {
    expect(parseRecent(JSON.stringify(["/a", 3, "", null, "/b", "/a/"]))).toEqual(["/a", "/b"]);
    expect(parseRecent("[]")).toEqual([]);
  });

  it("treats anything else as nothing stored", () => {
    expect(parseRecent(null)).toBeNull();
    expect(parseRecent("{")).toBeNull();
    expect(parseRecent('{"a":1}')).toBeNull();
  });
});

describe("folderLabels", () => {
  it("uses the folder name and adds parents only for equal names", () => {
    expect(folderLabels(["/work/app", "/home/app", "/work/lib/"])).toEqual(["app — work", "app — home", "lib"]);
    expect(folderLabels(["C:\\one\\app", "C:\\two\\app"])).toEqual(["app — one", "app — two"]);
  });

  it("goes further up when the parents are equal too", () => {
    expect(folderLabels(["/a/src/app", "/b/src/app"])).toEqual(["app — a/src", "app — b/src"]);
  });

  it("copes with a root and a top-level namesake", () => {
    expect(folderLabels(["/", "/app", "/x/app"])).toEqual(["/", "app", "app — x"]);
  });
});

describe("recentItems", () => {
  it("leaves out the current folder and disables missing ones", () => {
    expect(recentItems(["C:\\a", "/b", "/c"], "c:/A/", ["/c"])).toEqual([
      { path: "/b", label: "b", enabled: true },
      { path: "/c", label: "c", enabled: false },
    ]);
  });
});
