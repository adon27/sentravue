import { describe, expect, it } from "vitest";
import { withShape } from "./pictureShapes";
import { pictureShapes } from "../../services/livePrefs";

describe("remembered picture shapes", () => {
  it("sets one camera and keeps the others", () => {
    expect(withShape({ 1: "crop" }, 2, "original")).toEqual({ 1: "crop", 2: "original" });
  });
  it("returns a camera to the Settings default", () => {
    expect(withShape({ 1: "crop", 2: "original" }, 1, null)).toEqual({ 2: "original" });
  });
  it("reads only valid entries from the stored document", () => {
    expect(pictureShapes({ pictureShapes: { 3: "stretch", x: "crop", 4: "fill" } })).toEqual({ 3: "stretch" });
    expect(pictureShapes({ pictureShapes: [1, 2] })).toEqual({});
    expect(pictureShapes(null)).toEqual({});
  });
});
