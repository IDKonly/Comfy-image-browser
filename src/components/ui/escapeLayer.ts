import { useEffect, useRef } from "react";

/**
 * Esc belongs to the top-most open window only.
 *
 * Each dialog used to listen for Escape on `window` by itself, so a dialog opened on top of
 * another one (Refine Tags over the Workshop, Merge Tags over its filter lists) closed the
 * window underneath along with it — and the Workshop's typed prompts and results with that.
 * Layers register here in the order they open; a single listener hands each Escape to the
 * newest, which then decides what Escape means for it (close, deselect, or nothing while a
 * text field has focus).
 */
type EscapeHandler = (e: KeyboardEvent) => void;

const layers: { handle: EscapeHandler }[] = [];

const onKeyDown = (e: KeyboardEvent) => {
  if (e.key !== "Escape" || layers.length === 0) return;
  layers[layers.length - 1].handle(e);
};

/** Make the calling component an Escape layer while `active`; `handler` always sees the latest props. */
export function useEscapeLayer(handler: EscapeHandler, active = true) {
  const latest = useRef(handler);
  latest.current = handler;

  useEffect(() => {
    if (!active) return;
    const layer = { handle: (e: KeyboardEvent) => latest.current(e) };
    layers.push(layer);
    if (layers.length === 1) window.addEventListener("keydown", onKeyDown);
    return () => {
      const i = layers.indexOf(layer);
      if (i >= 0) layers.splice(i, 1);
      if (layers.length === 0) window.removeEventListener("keydown", onKeyDown);
    };
  }, [active]);
}

/** Inputs that are pressed rather than typed into: focus left on one must not swallow keys. */
const PRESSABLE_INPUTS = new Set(["checkbox", "radio", "button", "submit", "reset", "image", "color", "file"]);

/**
 * True while the focused element takes keys itself (text, numbers, a list or a slider), where
 * Escape, arrows and editing keys belong to the field. A checkbox only keeps focus because it
 * was clicked, and used to leave every viewer shortcut dead until the user clicked elsewhere.
 */
export const isTypingTarget = (el: Element | null): boolean => {
  if (!el) return false;
  const tag = el.tagName;
  if (tag === "INPUT") return !PRESSABLE_INPUTS.has((el as HTMLInputElement).type);
  return tag === "TEXTAREA" || tag === "SELECT" || !!(el as HTMLElement).isContentEditable;
};

/**
 * Narrower than `isTypingTarget`, for Escape: only fields holding typed text keep it. A list or
 * a slider has no use for Escape, so it should still close the window it sits in.
 */
export const isTextEntry = (el: Element | null): boolean =>
  isTypingTarget(el) && el!.tagName !== "SELECT" && (el as HTMLInputElement).type !== "range";
