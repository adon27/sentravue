// @vitest-environment jsdom
// D-05: toasts must not cover the main button of an open dialog or drawer
// (bottom-right). While one is open they move to the bottom-left.
import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { useApp } from "../services/store";
import { Snackbars, snackbarPosition } from "./Shell";

afterEach(() => {
  cleanup();
  document.querySelectorAll("[data-test-dialog]").forEach((d) => d.remove());
  useApp.setState({ toasts: [] });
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
