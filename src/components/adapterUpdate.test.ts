import { describe, expect, it } from "vitest";
import { adapterStatusText } from "./adapterUpdate";

const base = { package: "p", current: "0.115.1" };

describe("adapterStatusText", () => {
  it("reports failures", () => {
    expect(adapterStatusText({ ...base, latest: null, newer: false })).toBe("확인하지 못했어요");
  });
  it("reports a newer version", () => {
    expect(adapterStatusText({ ...base, latest: "0.119.0", newer: true })).toBe("새 버전 0.119.0이 있어요");
  });
  it("reports up to date", () => {
    expect(adapterStatusText({ ...base, latest: "0.115.1", newer: false })).toBe("최신 버전이에요");
  });
});
