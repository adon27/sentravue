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

describe("interface size on TVs and ultrawide screens", () => {
  it("keeps the 16:9 sizes when the height is given", () => {
    expect(autoSize(1920, 1080)).toBe(1.15);
    expect(autoSize(2560, 1440)).toBe(1.5);
    expect(autoSize(3840, 2160)).toBe(2); // 4K TV at 100%: like a 1920x1080 screen
  });
  it("enlarges 5K and 8K screens left at 100%", () => {
    expect(autoSize(5120, 2880)).toBe(2.5); // 5K
    expect(autoSize(7680, 4320)).toBe(4); // 8K TV: like a 1920x1080 screen
  });
  it("sizes ultrawides by their height, not as a 4K TV", () => {
    expect(autoSize(2560, 1080)).toBe(1.15); // 21:9, like 1080p
    expect(autoSize(3440, 1440)).toBe(1.5); // 34" 21:9, like 1440p (was 200%: 720 px tall)
    expect(autoSize(5120, 1440)).toBe(1.5); // 49" 32:9
  });
  it("leaves every screen at least 700 px tall after enlarging", () => {
    for (const [w, h] of [[1366, 768], [1920, 1080], [2560, 1080], [3440, 1440], [5120, 1440], [3840, 2160], [5120, 2880], [7680, 4320]]) {
      expect(h / autoSize(w, h), `${w}x${h}`).toBeGreaterThanOrEqual(700);
    }
  });
});
