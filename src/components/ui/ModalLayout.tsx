import React, { useEffect, useId, useRef } from "react";
import { X } from "lucide-react";
import { IconButton } from "./IconButton";
import { useEscapeLayer, isTextEntry } from "./escapeLayer";

const FOCUSABLE_SELECTOR = [
  'a[href]',
  'button:not([disabled])',
  'input:not([disabled])',
  'select:not([disabled])',
  'textarea:not([disabled])',
  '[tabindex]:not([tabindex="-1"])',
].join(', ');

interface ModalLayoutProps {
  onClose: () => void;
  title: string;
  subtitle?: string;
  icon?: React.ReactNode;
  /** Extra controls rendered in the header, left of the close button. */
  headerRight?: React.ReactNode;
  /** Fully-styled footer content (rendered below the scrollable body). */
  footer?: React.ReactNode;
  children: React.ReactNode;
  maxWidthClass?: string;
  heightClass?: string;
  zClass?: string;
  backdropClass?: string;
  closeOnBackdrop?: boolean;
  /** What Esc does; closes by default. A form that commits on blur ends the edit first. */
  onEscape?: () => void;
}

/**
 * The frame for dialogs: backdrop + panel + structured header (icon/title/subtitle/close) +
 * body slot + optional footer. Handles Esc-to-close and backdrop-click-to-close.
 *
 * One of the app's two frames: `ToolShell` is for the large tool panels (Workshop, Classifier,
 * Toolkit), this for everything that asks or sets something and goes away (Settings, Open Folder,
 * Move to NAS, Refine, Merge Tags). Batch Crop is a full-screen editor rather than a dialog.
 */
export const ModalLayout = ({
  onClose,
  title,
  subtitle,
  icon,
  headerRight,
  footer,
  children,
  maxWidthClass = "max-w-lg",
  heightClass = "",
  zClass = "z-50",
  backdropClass = "bg-black/80 backdrop-blur-xl",
  closeOnBackdrop = true,
  onEscape,
}: ModalLayoutProps) => {
  const titleId = useId();
  const dialogRef = useRef<HTMLDivElement>(null);

  // Capture prior focus on mount, move focus into the dialog if not already inside, and
  // restore prior focus on unmount.
  useEffect(() => {
    const prevFocused = document.activeElement as HTMLElement | null;
    const panel = dialogRef.current;
    if (panel && !panel.contains(document.activeElement)) {
      const first = panel.querySelector<HTMLElement>(FOCUSABLE_SELECTOR);
      (first ?? panel).focus();
    }
    return () => {
      if (prevFocused && typeof prevFocused.focus === "function" && document.contains(prevFocused)) {
        prevFocused.focus();
      }
    };
  }, []);

  const handleDialogKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (e.key !== "Tab") return;
    const panel = dialogRef.current;
    if (!panel) return;
    const focusables = Array.from(panel.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR))
      .filter(el => el.getAttribute("aria-hidden") !== "true" && el.tabIndex !== -1);
    if (focusables.length === 0) {
      e.preventDefault();
      panel.focus();
      return;
    }
    const first = focusables[0];
    const last = focusables[focusables.length - 1];
    const active = document.activeElement as HTMLElement | null;
    if (e.shiftKey) {
      if (active === first || !panel.contains(active) || active === panel) {
        e.preventDefault();
        last.focus();
      }
    } else if (active === last || !panel.contains(active)) {
      e.preventDefault();
      first.focus();
    }
  };

  // Only while this is the top-most window: a modal opened over a tool panel must not take
  // the panel down with it. When no custom `onEscape` is supplied, blur active text inputs first.
  useEscapeLayer(() => {
    if (onEscape) {
      onEscape();
      return;
    }
    const active = document.activeElement as HTMLElement | null;
    if (isTextEntry(active)) active?.blur();
    else onClose();
  });

  return (
    <div
      className={`fixed inset-0 ${zClass} ${backdropClass} flex items-center justify-center p-4 animate-in fade-in duration-300`}
      onMouseDown={closeOnBackdrop ? (e) => { if (e.target === e.currentTarget) onClose(); } : undefined}
    >
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        tabIndex={-1}
        onKeyDown={handleDialogKeyDown}
        className={`bg-solid-panel border border-white/10 rounded-3xl w-full ${maxWidthClass} ${heightClass} shadow-2xl overflow-hidden flex flex-col outline-none`}
      >
        <div className="p-6 border-b border-white/5 flex items-center justify-between shrink-0">
          <div className="flex items-center gap-3">
            {icon && (
              <div className="w-10 h-10 bg-blue-600/20 rounded-xl flex items-center justify-center">{icon}</div>
            )}
            <div>
              <h2 id={titleId} className="text-sm font-black uppercase tracking-widest text-left">{title}</h2>
              {subtitle && <p className="text-[10px] text-neutral-500 font-bold uppercase text-left">{subtitle}</p>}
            </div>
          </div>
          <div className="flex items-center gap-2">
            {headerRight}
            <IconButton label="Close" onClick={onClose} className="p-2 rounded-full">
              <X className="w-5 h-5" />
            </IconButton>
          </div>
        </div>

        <div className="flex-1 min-h-0 flex flex-col overflow-hidden">{children}</div>

        {footer}
      </div>
    </div>
  );
};
