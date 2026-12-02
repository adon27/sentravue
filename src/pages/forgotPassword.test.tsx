// @vitest-environment jsdom
// "Forgot password?" on the sign-in screen: the dialog explains both cases and
// starts the reset with Windows administrator rights.

import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (cmd: string, args: unknown) => invoke(cmd, args) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => undefined)) }));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ setFullscreen: () => Promise.resolve() }) }));

import { LoginScreen } from "./Auth";

beforeEach(() => {
  invoke.mockReset();
  invoke.mockResolvedValue(undefined);
});
afterEach(cleanup);

function openDialog(username = "") {
  render(<LoginScreen />);
  if (username) fireEvent.change(screen.getByLabelText("User name"), { target: { value: username } });
  fireEvent.click(screen.getByRole("button", { name: "Forgot password?" }));
  return screen.getByRole("dialog");
}

describe("forgot password", () => {
  it("explains what operators and administrators can do", () => {
    const dialog = openDialog();
    expect(dialog.textContent).toContain("ask a Sentravue administrator");
    expect(dialog.textContent).toContain("Windows administrator rights");
  });

  it("starts the reset for the user name typed on the sign-in screen", async () => {
    openDialog("chief");
    expect(screen.getByLabelText("Sentravue user name")).toHaveProperty("value", "chief");
    fireEvent.click(screen.getByRole("button", { name: /Reset with Windows administrator rights/ }));
    await waitFor(() => expect(invoke).toHaveBeenCalledWith("request_password_reset", { username: "chief" }));
    expect(await screen.findByText(/Sign in with the temporary password Windows showed/)).toBeTruthy();
    expect(screen.queryByRole("button", { name: /Reset with Windows administrator rights/ })).toBeNull();
  });

  it("shows why a reset did not happen", async () => {
    invoke.mockRejectedValue({ code: "invalid", message: "the Windows administrator approval was cancelled" });
    openDialog("chief");
    fireEvent.click(screen.getByRole("button", { name: /Reset with Windows administrator rights/ }));
    expect(await screen.findByText(/approval was cancelled/)).toBeTruthy();
  });

  it("needs a user name", () => {
    openDialog();
    expect(screen.getByRole("button", { name: /Reset with Windows administrator rights/ })).toHaveProperty("disabled", true);
  });
});
