// @vitest-environment jsdom
// Regression tests for the shared design-system components.

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { useState } from "react";
import { Field, Input, Modal, pageNumbers, PasswordInput, SegmentedControl, Status, statusTone, Tabs } from "./ui";

afterEach(cleanup);

describe("pageNumbers", () => {
  it("lists every page when there are few", () => {
    expect(pageNumbers(1, 3)).toEqual([1, 2, 3]);
  });
  it("collapses long ranges around the current page", () => {
    expect(pageNumbers(6, 20)).toEqual([1, null, 5, 6, 7, null, 20]);
    expect(pageNumbers(1, 20)).toEqual([1, 2, null, 20]);
    expect(pageNumbers(20, 20)).toEqual([1, null, 19, 20]);
  });
});

describe("Status", () => {
  it("shows text as well as colour, with a tone-specific shape", () => {
    const { container } = render(<Status status="auth_failed" />);
    expect(screen.getByText("Login rejected")).toBeTruthy();
    expect(container.querySelector("[data-tone=crit]")).not.toBeNull();
  });
  it("maps device states to tones", () => {
    expect(statusTone("online")).toBe("ok");
    expect(statusTone("offline")).toBe("crit");
    expect(statusTone("reconnecting")).toBe("warn");
    expect(statusTone("unknown")).toBe("neutral");
  });
  it("shows an empty recorder slot as 'No camera', not as a fault", () => {
    const { container } = render(<Status status="no_camera" />);
    expect(screen.getByText("No camera")).toBeTruthy();
    expect(container.querySelector("[data-tone=neutral]")).not.toBeNull();
  });
});

describe("Field", () => {
  it("keeps the label text as the first span's only text (e2e and accessibility contract)", () => {
    const { container } = render(
      <Field label="IP address or host name" required>
        <Input />
      </Field>,
    );
    const label = container.querySelector("label")!;
    expect(label.querySelector("span")!.textContent).toBe("IP address or host name");
    expect(screen.getByLabelText("IP address or host name")).toBeTruthy();
  });
  it("announces errors", () => {
    render(
      <Field label="Name" error="Device name is required.">
        <Input />
      </Field>,
    );
    expect(screen.getByRole("alert").textContent).toContain("Device name is required.");
  });
});

describe("PasswordInput", () => {
  it("toggles between hidden and shown", () => {
    render(<PasswordInput aria-label="Password" defaultValue="secret" />);
    const input = screen.getByLabelText("Password") as HTMLInputElement;
    expect(input.type).toBe("password");
    fireEvent.click(screen.getByRole("button", { name: "Show password" }));
    expect(input.type).toBe("text");
    fireEvent.click(screen.getByRole("button", { name: "Hide password" }));
    expect(input.type).toBe("password");
  });
});

describe("SegmentedControl", () => {
  it("is a radio group that reports changes", () => {
    const onChange = vi.fn();
    render(
      <SegmentedControl
        label="Add method"
        value="manual"
        onChange={onChange}
        options={[
          { id: "manual", label: "Manual Add" },
          { id: "batch", label: "Batch Import" },
        ]}
      />,
    );
    const manual = screen.getByRole("radio", { name: "Manual Add" });
    expect(manual.getAttribute("aria-checked")).toBe("true");
    fireEvent.click(screen.getByRole("radio", { name: "Batch Import" }));
    expect(onChange).toHaveBeenCalledWith("batch");
  });
});

describe("Tabs", () => {
  function Harness() {
    const [tab, setTab] = useState<"list" | "encode" | "other">("list");
    return (
      <Tabs
        value={tab}
        onChange={setTab}
        tabs={[
          { id: "list", label: "Device List" },
          { id: "encode", label: "Encode Device", disabled: true },
          { id: "other", label: "Other" },
        ]}
      />
    );
  }
  it("moves with arrow keys and skips unavailable tabs", () => {
    render(<Harness />);
    fireEvent.keyDown(screen.getByRole("tab", { name: "Device List" }), { key: "ArrowRight" });
    expect(screen.getByRole("tab", { name: "Other" }).getAttribute("aria-selected")).toBe("true");
  });
  it("does not select an unavailable tab on click", () => {
    render(<Harness />);
    fireEvent.click(screen.getByRole("tab", { name: "Encode Device" }));
    expect(screen.getByRole("tab", { name: "Device List" }).getAttribute("aria-selected")).toBe("true");
  });
});

describe("Modal", () => {
  it("is labelled, focuses its first control and closes on Escape", () => {
    const onClose = vi.fn();
    render(
      <Modal title="Add device" onClose={onClose}>
        <Input aria-label="Name" />
      </Modal>,
    );
    expect(screen.getByRole("dialog", { name: "Add device" })).toBeTruthy();
    expect(document.activeElement).toBe(screen.getByLabelText("Name"));
    fireEvent.keyDown(window, { key: "Escape" });
    expect(onClose).toHaveBeenCalled();
  });
});
