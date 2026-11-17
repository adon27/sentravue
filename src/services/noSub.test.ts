// @vitest-environment jsdom
import { beforeEach, describe, expect, it } from "vitest";
import { forgetNoSub, loadNoSub, rememberNoSub } from "./noSub";

describe("cameras without a sub stream", () => {
  beforeEach(() => window.localStorage.clear());

  it("are remembered, forgotten, and retried after a week", () => {
    const t = Date.parse("2026-11-17T10:00:00Z");
    rememberNoSub(299, t);
    rememberNoSub(310, t);
    expect([...loadNoSub(t + 1000)].sort()).toEqual([299, 310]);
    forgetNoSub(310);
    expect([...loadNoSub(t + 1000)]).toEqual([299]);
    expect(loadNoSub(t + 8 * 24 * 3600 * 1000).size).toBe(0);
  });

  it("survives damaged storage", () => {
    window.localStorage.setItem("culvms.noSubStream", "[1,2");
    expect(loadNoSub().size).toBe(0);
  });
});
