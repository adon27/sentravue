import { useEffect } from "react";
import { useApp } from "./services/store";
import { LockScreen, LoginScreen, SetupScreen } from "./pages/Auth";
import { Shell } from "./components/Shell";
import { Spinner } from "./components/ui";

export function App() {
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
          <Spinner label="Starting CUL VMS" />
        </div>
      );
    case "fatal":
      return (
        <div className="flex h-full flex-col items-center justify-center gap-2 p-8 text-center">
          <div className="text-base font-semibold text-crit">CUL VMS could not start</div>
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
