// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";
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

  it("is not rewritten on every status update of a live tile", () => {
    const t = Date.parse("2026-11-17T10:00:00Z");
    rememberNoSub(299, t);
    const writes = vi.spyOn(Storage.prototype, "setItem");
    for (let i = 1; i <= 50; i++) rememberNoSub(299, t + i * 2000);
    forgetNoSub(400);
    expect(writes).not.toHaveBeenCalled();
    rememberNoSub(299, t + 25 * 3600 * 1000);
    expect(writes).toHaveBeenCalledTimes(1);
    writes.mockRestore();
  });

  it("survives damaged storage", () => {
    window.localStorage.setItem("sentravue.noSubStream", "[1,2");
    expect(loadNoSub().size).toBe(0);
  });
});
