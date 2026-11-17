import { describe, expect, it } from "vitest";
import { fitBox } from "./aspect";

describe("window scale", () => {
  it("fits a 4:3 box in a wide tile, centred", () => {
    expect(fitBox(1600, 900, 4 / 3)).toEqual({ left: 200, top: 0, width: 1200, height: 900 });
  });
  it("fits a 16:9 box in a tall tile, centred", () => {
    expect(fitBox(400, 600, 16 / 9)).toEqual({ left: 0, top: 187.5, width: 400, height: 225 });
  });
  it("is empty for a hidden tile", () => {
    expect(fitBox(0, 600, 16 / 9).width).toBe(0);
  });
});
