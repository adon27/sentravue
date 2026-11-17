// Persistent warning when this computer cannot decode H.265 in hardware.
// The site's cameras send H.265, so live view and playback may not play.
// Data: decoder_capability (null while the start-up check runs; nothing is
// shown when the result is unknown). The text is the backend's summary.

import { TriangleAlert } from "lucide-react";
import { useEffect, useState } from "react";
import { api, type DecoderCapability } from "../services/api";
import { useApp } from "../services/store";

/** Whether to warn. Exported for tests. */
export function shouldWarn(c: DecoderCapability | null): c is DecoderCapability {
  return !!c && c.checked && !c.hevc_hardware;
}

export function DecoderBanner() {
  const can = useApp((s) => s.can);
  const openSettings = useApp((s) => s.openSettings);
  const [cap, setCap] = useState<DecoderCapability | null>(null);

  useEffect(() => {
    let alive = true;
    let tries = 0;
    let timer: number | undefined;
    const ask = () =>
      api
        .decoderCapability()
        .then((c) => {
          if (!alive) return;
          if (c === null && tries++ < 20) timer = window.setTimeout(ask, 1000);
          else setCap(c);
        })
        .catch(() => undefined);
    void ask();
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  }, []);

  if (!shouldWarn(cap)) return null;
  return (
    <div role="alert" className="flex shrink-0 items-start gap-3 border-b border-warn/40 bg-warn/10 px-4 py-2 text-[13px]">
      <TriangleAlert size={17} className="mt-0.5 shrink-0 text-warn" aria-hidden />
      <div className="min-w-0 flex-1">
        <span className="font-medium text-fg">This computer cannot decode H.265 video in hardware. </span>
        <span data-selectable className="text-muted">
          {cap.summary}
        </span>
      </div>
      {can("settings.manage") && (
        <button type="button" onClick={() => openSettings("diagnostics")} className="shrink-0 text-[12.5px] font-medium text-accent hover:underline">
          Details
        </button>
      )}
    </div>
  );
}
