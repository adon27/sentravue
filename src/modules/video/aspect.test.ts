import { describe, expect, it } from "vitest";
import { ASPECT_LABELS, canvasFit, DEFAULT_ASPECT, fitBox, isAspectMode, pictureShapeFor } from "./aspect";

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

describe("picture shape", () => {
  it("stretches to fill by default, as SmartPSS does", () => {
    expect(DEFAULT_ASPECT).toBe("stretch");
    expect(Object.keys(ASPECT_LABELS)[0]).toBe("stretch");
    expect(ASPECT_LABELS.stretch).toBe("Stretch to fill (as SmartPSS)");
  });
  it("stretch shows the whole picture with no bands", () => {
    expect(canvasFit("stretch")).toBe("object-fill");
  });
  it("original keeps the shape and may leave bands", () => {
    expect(canvasFit("original")).toBe("object-contain");
  });
  it("crop fills the tile by cutting the edges", () => {
    expect(canvasFit("crop")).toBe("object-cover");
    expect(ASPECT_LABELS.crop).toBe("Crop to fill");
  });
  it("uses a camera's remembered shape, else the default setting", () => {
    expect(pictureShapeFor({ 7: "original" }, 7, "stretch")).toBe("original");
    expect(pictureShapeFor({ 7: "original" }, 8, "stretch")).toBe("stretch");
    expect(pictureShapeFor({}, 8, "crop")).toBe("crop");
  });
  it("ignores unknown values", () => {
    expect(isAspectMode("fill")).toBe(false);
    expect(isAspectMode("16:9")).toBe(true);
    expect(pictureShapeFor({ 7: "nonsense" as never }, 7, "stretch")).toBe("stretch");
  });
});
