import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import { AppErrorBoundary } from "./components/ErrorBoundary";
import "./styles/index.css";
import { applyInterfaceSize, loadInterfaceSize } from "./services/uiZoom";

// Interface size for this screen (Settings > Display), before the first paint.
void applyInterfaceSize(loadInterfaceSize());

// The application is a tool, not a document: suppress the browser context
// menu except in text fields, where cut/copy/paste is expected.
window.addEventListener("contextmenu", (e) => {
  const tag = (e.target as HTMLElement | null)?.tagName;
  if (tag !== "INPUT" && tag !== "TEXTAREA") e.preventDefault();
});

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <AppErrorBoundary>
      <App />
    </AppErrorBoundary>
  </StrictMode>,
);
