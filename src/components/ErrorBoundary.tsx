// Error boundaries (audit FE-01 / ARC-06). A render error in one page must
// not blank the whole operator console: the page shows what failed and a
// "Reload page" button, while the top bar, sidebar and locking keep working.
// A last-resort boundary around the whole app offers to reload the window.

import { Component, type ErrorInfo, type ReactNode } from "react";

interface State {
  error: Error | null;
}

export class PageErrorBoundary extends Component<{ page: string; children: ReactNode }, State> {
  state: State = { error: null };

  static getDerivedStateFromError(error: Error): State {
    return { error };
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error(`Sentravue: the ${this.props.page} page failed to render`, error, info.componentStack);
  }

  render() {
    if (!this.state.error) return this.props.children;
    return (
      <div role="alert" className="m-5 flex max-w-2xl flex-col gap-3 rounded-xl border border-crit/45 bg-crit/8 p-5">
        <h1 className="text-[19px] font-semibold">This page failed to display</h1>
        <p className="text-[13px] text-muted">The rest of Sentravue keeps working: use the menu on the left, or reload this page. If it happens again, note what you did and tell the administrator.</p>
        <pre data-selectable className="max-h-40 overflow-auto rounded-lg bg-c-lowest p-3 font-mono text-[11.5px] whitespace-pre-wrap text-crit">
          {this.state.error.message || String(this.state.error)}
        </pre>
        <div>
          <button
            type="button"
            onClick={() => this.setState({ error: null })}
            className="h-[34px] rounded-full bg-accent-strong px-4 text-[13px] font-medium text-accent-fg hover:bg-accent-hover"
          >
            Reload page
          </button>
        </div>
      </div>
    );
  }
}

export class AppErrorBoundary extends Component<{ children: ReactNode }, State> {
  state: State = { error: null };

  static getDerivedStateFromError(error: Error): State {
    return { error };
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error("Sentravue: the application failed to render", error, info.componentStack);
  }

  render() {
    if (!this.state.error) return this.props.children;
    return (
      <div role="alert" className="flex h-full flex-col items-center justify-center gap-3 p-8 text-center">
        <h1 className="text-xl font-semibold">Sentravue hit an unexpected error</h1>
        <p className="max-w-xl text-[13px] text-muted">Recordings and the backend keep running. Reload the window to continue; details are in the application log.</p>
        <pre data-selectable className="max-w-xl overflow-auto rounded-lg bg-c-lowest p-3 font-mono text-[11.5px] whitespace-pre-wrap text-crit">
          {this.state.error.message || String(this.state.error)}
        </pre>
        <button type="button" onClick={() => window.location.reload()} className="h-[34px] rounded-full bg-accent-strong px-4 text-[13px] font-medium text-accent-fg">
          Reload window
        </button>
      </div>
    );
  }
}
