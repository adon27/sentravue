import { describe, expect, it } from "vitest";
import { plainStreamError } from "./messages";

describe("plain stream errors", () => {
  it("turns common raw errors into plain words", () => {
    expect(plainStreamError("sub stream request failed (404)")).toBe("The camera has no such stream.");
    expect(plainStreamError("RTSP connect timed out after 10 s")).toBe("The camera did not answer.");
    expect(plainStreamError("tcp connect: connection refused (os error 10061)")).toBe("Cannot reach the recorder.");
    expect(plainStreamError("viewer limit reached")).toMatch(/^Live stream limit reached/);
    // The backend's own wording (stream manager open_viewer).
    expect(
      plainStreamError("the limit of 64 simultaneous live streams has been reached; close a view or raise the limit in Settings"),
    ).toBe("Live stream limit reached. Use a smaller grid, or raise the limit in Settings › Streaming.");
    expect(plainStreamError("H.265 cannot be decoded on this computer.")).toBe("This video format cannot be shown here.");
  });
  it("keeps text it does not know, and nothing for nothing", () => {
    expect(plainStreamError("Something odd")).toBe("Something odd");
    expect(plainStreamError("  ")).toBe("");
  });
});
