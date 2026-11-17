import { describe, expect, it } from "vitest";
import { autoSize } from "./uiZoom";

describe("interface size", () => {
  it("keeps 100% from laptops to 1080p and 1440p at Windows scaling, enlarges on wide 4K", () => {
    expect(autoSize(1280)).toBe(1); // laptop at 150%
    expect(autoSize(1100)).toBe(0.9); // small screen
    expect(autoSize(1920)).toBe(1.15); // 1080p
    expect(autoSize(2560)).toBe(1.5); // 1440p at 100%, 4K at 150%
    expect(autoSize(3840)).toBe(2); // 4K at 100%
  });
});
