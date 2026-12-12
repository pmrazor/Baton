import { describe, expect, it } from "vitest";
import { appStorageKeys, errorMessage, errorReport } from "./errorReport";

describe("appStorageKeys", () => {
  it("keeps only baton.* keys", () => {
    expect(appStorageKeys(["baton.theme", "other", "baton.", "xbaton.a", "baton.launch.claude"])).toEqual([
      "baton.theme",
      "baton.",
      "baton.launch.claude",
    ]);
  });
});

describe("errorReport", () => {
  it("includes message, stack, component stack, user agent and version", () => {
    const e = new Error("boom");
    const r = errorReport(e, "\n  at Foo\n  at Bar", "1.2.3");
    expect(r).toContain("Error: boom");
    expect(r).toContain("Component stack:");
    expect(r).toContain("at Foo");
    expect(r).toContain("User agent:");
    expect(r).toContain("Version: 1.2.3");
  });
  it("handles non-Error values", () => {
    expect(errorMessage("x")).toBe("x");
    expect(errorMessage({ a: 1 })).toBe('{"a":1}');
    expect(errorReport(undefined)).toContain("Error:");
  });
});
