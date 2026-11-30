// Rename a camera (SmartPSS: right-click > Rename). The name changes on the
// recorder too where it allows it; Sentravue always takes the new name.

import { useState } from "react";
import { api, errorMessage } from "../services/api";
import { useApp } from "../services/store";
import { Button, Field, Input, Modal, Notice } from "./ui";

export function RenameCameraDialog({ id, name, recorder, onDone, onClose }: { id: number; name: string; recorder?: string; onDone: () => void; onClose: () => void }) {
  const [value, setValue] = useState(name);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const trimmed = value.trim();
  const valid = trimmed.length > 0 && trimmed.length <= 63 && trimmed !== name;

  const save = async () => {
    // Enter and the button can both fire before the first save ends.
    if (busy || !valid) return;
    setBusy(true);
    setError(null);
    try {
      const r = await api.renameChannel(id, trimmed);
      const toast = useApp.getState().toast;
      if (r.on_device) toast("success", `Renamed to "${r.channel.name}", on the recorder too.`);
      else toast("warning", `Renamed to "${r.channel.name}" in Sentravue. The recorder kept its name: ${r.device_message}`);
      onDone();
      onClose();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal
      title={recorder ? `Rename ${name} (${recorder})` : `Rename ${name}`}
      onClose={onClose}
      width={420}
      footer={
        <>
          <Button variant="tonal" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="filled" busy={busy} disabled={!valid} onClick={() => void save()}>
            Rename
          </Button>
        </>
      }
    >
      <div className="grid gap-3">
        <Field label="New name">
          <Input autoFocus value={value} maxLength={63} onChange={(e) => setValue(e.target.value)} onKeyDown={(e) => e.key === "Enter" && void save()} />
        </Field>
        {error && <Notice tone="crit">{error}</Notice>}
      </div>
    </Modal>
  );
}
