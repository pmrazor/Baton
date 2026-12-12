import { describe, expect, it } from "vitest";
import { isWebUrl, shouldOpenTerminalLink, terminalLinkHint } from "./terminalLinks";

describe("shouldOpenTerminalLink", () => {
  it("uses Cmd on macOS and ignores Ctrl there", () => {
    expect(shouldOpenTerminalLink({ ctrlKey: false, metaKey: true }, true)).toBe(true);
    expect(shouldOpenTerminalLink({ ctrlKey: true, metaKey: false }, true)).toBe(false);
  });

  it("uses Ctrl elsewhere and ignores Cmd there", () => {
    expect(shouldOpenTerminalLink({ ctrlKey: true, metaKey: false }, false)).toBe(true);
    expect(shouldOpenTerminalLink({ ctrlKey: false, metaKey: true }, false)).toBe(false);
  });

  it("does not open on a plain click", () => {
    expect(shouldOpenTerminalLink({ ctrlKey: false, metaKey: false }, true)).toBe(false);
    expect(shouldOpenTerminalLink({ ctrlKey: false, metaKey: false }, false)).toBe(false);
  });
});

describe("isWebUrl", () => {
  it("allows http and https", () => {
    expect(isWebUrl("http://localhost:5173/")).toBe(true);
    expect(isWebUrl("https://example.com/path?q=1")).toBe(true);
  });

  it("rejects other schemes and invalid URLs", () => {
    expect(isWebUrl("file:///etc/passwd")).toBe(false);
    expect(isWebUrl("javascript:alert(1)")).toBe(false);
    expect(isWebUrl("mailto:someone@example.com")).toBe(false);
    expect(isWebUrl("not a url")).toBe(false);
  });
});

describe("terminalLinkHint", () => {
  it("names the modifier for the platform", () => {
    expect(terminalLinkHint(true)).toContain("⌘");
    expect(terminalLinkHint(false)).toContain("Ctrl");
  });
});
