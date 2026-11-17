// @vitest-environment jsdom
// Page shortcuts stay quiet while a context menu is open.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(() => new Promise(() => undefined)) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => undefined)) }));

import { hotkeyBlocked } from ".";
import { useApp } from "../services/store";

const key = (k: string) => {
  const e = new KeyboardEvent("keydown", { key: k, bubbles: true, cancelable: true });
  Object.defineProperty(e, "target", { value: document.body });
  return e;
};

beforeEach(() => useApp.setState({ phase: "ready" }));
afterEach(() => {
  document.body.innerHTML = "";
});

describe("hotkeyBlocked", () => {
  it("blocks page shortcuts while a context menu is open", () => {
    expect(hotkeyBlocked(key("Delete"))).toBe(false);
    const menu = document.createElement("div");
    menu.setAttribute("role", "menu");
    document.body.appendChild(menu);
    expect(hotkeyBlocked(key("Delete"))).toBe(true);
    expect(hotkeyBlocked(key("ArrowDown"))).toBe(true);
    expect(hotkeyBlocked(key("1"))).toBe(true);
    menu.remove();
    expect(hotkeyBlocked(key("Delete"))).toBe(false);
  });
});
