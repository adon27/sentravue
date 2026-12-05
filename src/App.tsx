import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useApp } from "./services/store";
import { toggleWindowFullscreen } from "./services/windowFullscreen";
import { LockScreen, LoginScreen, SetupScreen } from "./pages/Auth";
import { Shell } from "./components/Shell";
import { Confirm, Spinner } from "./components/ui";

export function App() {
  const [askClose, setAskClose] = useState(false);
  // The window's X asks first: closing stops live view, alarms and
  // recordings. (A second X within 10 s closes anyway.)
  useEffect(() => {
    const un = listen("vms://close-requested", () => setAskClose(true));
    return () => {
      void un.then((f) => f());
    };
  }, []);
  // The app starts full screen, without a title bar: F11 leaves and returns.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "F11" || e.repeat) return;
      e.preventDefault();
      void toggleWindowFullscreen();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);
  return (
    <>
      <Screen />
      {askClose && (
        // Above the lock screen (z-[100]): the X also asks while the session is
        // locked, and a dialog hidden behind it made the first X look ignored.
        <div data-close-confirm className="relative z-[200]">
          <Confirm
            title="Close Sentravue?"
            message="Live view, alarms and recordings stop until Sentravue is opened again."
            confirmLabel="Close Sentravue"
            danger
            onCancel={() => setAskClose(false)}
            onConfirm={() => void invoke("confirm_close").catch(() => setAskClose(false))}
          />
        </div>
      )}
    </>
  );
}

function Screen() {
  const phase = useApp((s) => s.phase);
  const fatal = useApp((s) => s.fatal);
  const boot = useApp((s) => s.boot);

  useEffect(() => {
    void boot();
  }, [boot]);

  switch (phase) {
    case "loading":
      return (
        <div className="flex h-full items-center justify-center">
          <Spinner label="Starting Sentravue" />
        </div>
      );
    case "fatal":
      return (
        <div className="flex h-full flex-col items-center justify-center gap-2 p-8 text-center">
          <div className="text-base font-semibold text-crit">Sentravue could not start</div>
          <div data-selectable className="max-w-xl text-xs text-muted">
            {fatal}
          </div>
          <div className="text-xs text-faint">Details are written to the application log.</div>
        </div>
      );
    case "setup":
      return <SetupScreen />;
    case "login":
      return <LoginScreen />;
    case "locked":
      return (
        <>
          {/* The shell stays mounted so layouts are restored on unlock, but
              it is inert and hidden behind the lock screen. */}
          <div inert aria-hidden className="h-full">
            <Shell locked />
          </div>
          <LockScreen />
        </>
      );
    case "ready":
      return <Shell locked={false} />;
  }
}
