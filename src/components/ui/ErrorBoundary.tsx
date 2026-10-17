import React from "react";
import { AlertTriangle } from "lucide-react";

interface ErrorBoundaryProps {
  /** What failed, in words the user knows ("Settings", "Workshop"). */
  name: string;
  /** Closes the panel that failed; offered next to "Try again". */
  onClose?: () => void;
  /** Draw the notice in place (for panels inside the main window) instead of over everything. */
  inline?: boolean;
  /** Box for the in-place notice, so it takes the failed panel's slot in the layout. */
  inlineClassName?: string;
  /** The whole app failed: the only way on is to reload the window. */
  fatal?: boolean;
  children: React.ReactNode;
}

interface ErrorBoundaryState {
  error: Error | null;
}

/**
 * Keeps a rendering crash inside the part that crashed.
 *
 * React unmounts the entire tree on an uncaught render error, so one unexpected value in a
 * single panel (Settings, for one, given a missing keychain entry) used to leave the whole
 * window blank — library, viewer and all — until the app was restarted.
 */
export class ErrorBoundary extends React.Component<ErrorBoundaryProps, ErrorBoundaryState> {
  state: ErrorBoundaryState = { error: null };

  static getDerivedStateFromError(error: Error): ErrorBoundaryState {
    return { error };
  }

  componentDidCatch(error: Error, info: React.ErrorInfo) {
    console.error(`[${this.props.name}] crashed:`, error, info.componentStack);
  }

  private reset = () => this.setState({ error: null });

  render() {
    const { error } = this.state;
    if (!error) return this.props.children;
    const { name, onClose, inline, inlineClassName, fatal } = this.props;

    const card = (
      <div role="alert" className="max-w-md w-full bg-solid-panel border border-red-500/30 rounded-2xl p-5 space-y-3 shadow-2xl text-left">
        <div className="flex items-center gap-2 text-red-400">
          <AlertTriangle className="w-4 h-4 shrink-0" />
          <h2 className="text-[11px] font-black uppercase tracking-widest">{name} stopped working</h2>
        </div>
        <p className="text-[11px] text-neutral-400 leading-relaxed">
          {fatal
            ? "ComfyView hit an error it could not recover from. Reloading the window keeps your settings and folder."
            : "The rest of ComfyView is unaffected. You can try again, or close this and carry on."}
        </p>
        <pre className="text-[10px] font-mono text-red-300/90 bg-black/40 border border-white/5 rounded-lg p-2 max-h-40 overflow-auto whitespace-pre-wrap break-all">
          {error.message || String(error)}
        </pre>
        <div className="flex justify-end gap-2">
          {fatal ? (
            <button
              onClick={() => window.location.reload()}
              className="px-4 py-2 rounded-xl bg-blue-600 hover:bg-blue-500 text-[10px] font-black uppercase tracking-widest text-white"
            >
              Reload window
            </button>
          ) : (
            <>
              <button
                onClick={this.reset}
                className="px-4 py-2 rounded-xl bg-solid-active hover:bg-neutral-700 text-[10px] font-black uppercase tracking-widest text-neutral-200"
              >
                Try again
              </button>
              {onClose && (
                <button
                  onClick={() => { this.reset(); onClose(); }}
                  className="px-4 py-2 rounded-xl bg-blue-600 hover:bg-blue-500 text-[10px] font-black uppercase tracking-widest text-white"
                >
                  Close {name}
                </button>
              )}
            </>
          )}
        </div>
      </div>
    );

    return inline
      ? <div className={`${inlineClassName ?? 'flex-1 min-h-0 w-full'} flex items-center justify-center p-6`}>{card}</div>
      : <div className="fixed inset-0 z-[150] bg-black/70 backdrop-blur-sm flex items-center justify-center p-6">{card}</div>;
  }
}
