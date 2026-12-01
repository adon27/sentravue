import { describe, expect, it } from "vitest";
import { ASPECT_LABELS, canvasFit, DEFAULT_ASPECT, fitBox, isAspectMode, MAX_STRETCH_RATIO, pictureShapeFor, stretchCap } from "./aspect";

describe("stretch on very wide tiles (ultrawide screens)", () => {
  it("fills the tile as before up to 16:9, the shape of a normal screen or TV", () => {
    expect(stretchCap(640, 360, 704, 576)).toBeNull(); // 16:9 tile, squeezed 16:9 sub stream
    expect(stretchCap(640, 480, 1920, 1080)).toBeNull(); // 4:3 tile
    expect(stretchCap(500, 700, 1280, 720)).toBeNull(); // tall tile: unchanged
    expect(stretchCap(1500, 1300, 320, 240)).toBeNull(); // 2x2 grid beside the camera list
  });
  it("stops at 16:9 on a wider tile, so a 4:3 camera is not pulled out of shape", () => {
    // 4x4 grid on a 5120x1440 (32:9) screen: about 1180 x 345 per tile.
    expect(stretchCap(1180, 345, 320, 240)).toBe(MAX_STRETCH_RATIO);
    const box = fitBox(1180, 345, stretchCap(1180, 345, 320, 240)!);
    expect(box.height).toBe(345);
    expect(box.width).toBeCloseTo(613.3, 1);
    expect(box.left).toBeCloseTo(283.3, 1);
  });
  it("lets a panoramic camera keep its own wider shape", () => {
    expect(stretchCap(1180, 345, 3840, 1080)).toBeNull(); // 32:9 camera in a 3.4:1 tile: fills
    expect(stretchCap(3000, 500, 3840, 1080)).toBeCloseTo(3840 / 1080); // 6:1 tile: capped at the camera's 32:9
  });
  it("uses 16:9 while the picture size is not known yet", () => {
    expect(stretchCap(1180, 345, 0, 0)).toBe(MAX_STRETCH_RATIO);
    expect(stretchCap(0, 345, 320, 240)).toBeNull();
  });
});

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
