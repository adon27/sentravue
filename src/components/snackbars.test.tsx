// @vitest-environment jsdom
// D-05: toasts must not cover the main button of an open dialog or drawer
// (bottom-right). While one is open they move to the bottom-left.
import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { useApp } from "../services/store";
import { Snackbars, bottomBarOffset, snackbarPosition } from "./Shell";

afterEach(() => {
  cleanup();
  document.querySelectorAll("[data-test-dialog]").forEach((d) => d.remove());
  useApp.setState({ toasts: [] });
});

describe("repeated messages (D-23)", () => {
  it("shows the same message once, and a different one beside it", () => {
    const { toast } = useApp.getState();
    const a = toast("info", "No more frames here – press Play");
    const b = toast("info", "No more frames here – press Play");
    toast("info", "Tour stopped");
    const shown = useApp.getState().toasts;
    expect(shown.map((t) => t.text)).toEqual(["No more frames here – press Play", "Tour stopped"]);
    // The repeat replaces the first (new id, so its time starts again).
    expect(b).not.toBe(a);
    expect(shown[0].id).toBe(b);
  });
});

describe("toast placement above a bottom bar (D-14)", () => {
  it("has no offset without a marked bar", () => {
    expect(bottomBarOffset(document, 900)).toBeNull();
  });

  it("sits 16 px above a marked bottom bar", () => {
    const bar = document.createElement("div");
    bar.setAttribute("data-snackbar-above", "");
    bar.setAttribute("data-test-dialog", "");
    bar.getBoundingClientRect = () => ({ top: 854, bottom: 900, left: 0, right: 1440, width: 1440, height: 46, x: 0, y: 854, toJSON: () => ({}) });
    document.body.appendChild(bar);
    expect(bottomBarOffset(document, 900)).toBe(62);
  });
});

describe("toast placement (D-05)", () => {
  it("is bottom-right normally and bottom-left while a dialog is open", () => {
    expect(snackbarPosition(false)).toContain("right-4");
    expect(snackbarPosition(true)).toContain("left-4");
    expect(snackbarPosition(true)).not.toContain("right-");
  });

  it("moves aside when a dialog opens and back when it closes", async () => {
    render(<Snackbars />);
    act(() => useApp.getState().toast("success", "Exported to E:\\exports\\clip.mp4"));
    const stack = screen.getByRole("status");
    expect(stack.className).toContain("right-4");

    const dialog = document.createElement("div");
    dialog.setAttribute("role", "dialog");
    dialog.setAttribute("data-test-dialog", "");
    await act(async () => {
      document.body.appendChild(dialog);
      await new Promise((r) => setTimeout(r, 0));
    });
    expect(stack.className).toContain("left-4");
    expect(stack.className).not.toContain("right-4");

    await act(async () => {
      dialog.remove();
      await new Promise((r) => setTimeout(r, 0));
    });
    expect(stack.className).toContain("right-4");
  });
});
