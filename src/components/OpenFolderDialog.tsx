import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { create } from "zustand";
import { open as openNative } from "@tauri-apps/plugin-dialog";
import { ChevronDown, ChevronRight, Clock, Folder, FolderOpen, HardDrive, Loader2, Monitor, Star, X } from "lucide-react";
import { api, FolderNode, nasLocalRoot } from "../api";
import { useAppStore } from "../store/useAppStore";
import { ModalLayout } from "./ui";

const useOpenFolder = create<{ open: boolean }>(() => ({ open: false }));
/** Show the Open Folder dialog. */
export const openFolderDialog = () => useOpenFolder.setState({ open: true });
const close = () => useOpenFolder.setState({ open: false });

type Source = "nas" | "pc" | "recent";
type Children = FolderNode[] | "loading" | { error: string };

const norm = (p: string) => p.replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
const join = (dir: string, name: string) => dir.replace(/\/+$/, "") + "/" + name;
const baseName = (p: string) => p.replace(/\\/g, "/").replace(/\/+$/, "").split("/").pop() || p;

/** The folder holding `p`, by name — "" for a drive root, which has none to show. */
const parentName = (p: string) => {
  const parts = p.replace(/\\/g, "/").replace(/\/+$/, "").split("/");
  return parts.length > 1 ? parts[parts.length - 2] : "";
};

/** Whether `path` is `root` itself or sits below it. */
const under = (root: string, path: string) => norm(path) === norm(root) || norm(path).startsWith(norm(root) + "/");

/** `target` and the folders between `root` and it, top down (empty when `target` isn't below `root`). */
function chain(root: string, target: string): string[] {
  const r = norm(root), t = target.replace(/\\/g, "/").replace(/\/+$/, "");
  if (!(norm(t) === r || norm(t).startsWith(r + "/"))) return [];
  const parts = t.slice(r.length).split("/").filter(Boolean);
  const out: string[] = [];
  let at = root.replace(/\\/g, "/");
  for (const part of parts) { at = join(at, part); out.push(at); }
  return out;
}

interface Row {
  node: FolderNode;
  depth: number;
}

interface OpenFolderDialogProps {
  onOpen: (path: string) => void;
}

/**
 * Open Folder as a tree: the NAS folder (read through the server, with image counts), this PC's
 * drives, and recent folders. Double-click or Enter opens; arrows move, Right/Left expand and
 * collapse. "Browse…" falls back to the system folder picker.
 */
export const OpenFolderDialog = ({ onOpen }: OpenFolderDialogProps) => {
  const isOpen = useOpenFolder(s => s.open);
  const recentFolders = useAppStore(s => s.recentFolders);
  const favoriteFolders = useAppStore(s => s.favoriteFolders);
  const toggleFavoriteFolder = useAppStore(s => s.toggleFavoriteFolder);
  const recursive = useAppStore(s => s.recursive);
  const setRecursive = useAppStore(s => s.setRecursive);

  const [nasRoot, setNasRoot] = useState<string | null>(null);
  const [source, setSource] = useState<Source>("pc");
  const [drives, setDrives] = useState<FolderNode[] | null>(null);
  const [children, setChildren] = useState<Map<string, Children>>(new Map());
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const [selected, setSelected] = useState<string | null>(null);
  const listRef = useRef<HTMLDivElement>(null);
  // Children by path, readable inside async loaders without re-creating them.
  const childrenRef = useRef(children);
  childrenRef.current = children;
  const navSeqRef = useRef(0);

  const load = useCallback(async (path: string): Promise<FolderNode[]> => {
    const key = norm(path);
    const have = childrenRef.current.get(key);
    if (Array.isArray(have)) return have;
    setChildren(m => new Map(m).set(key, "loading"));
    try {
      const res = await api.folderTree(path);
      const list = Array.isArray(res) ? res : [];
      setChildren(m => new Map(m).set(key, list));
      return list;
    } catch (e) {
      setChildren(m => new Map(m).set(key, { error: String(e) }));
      return [];
    }
  }, []);

  /** Expand down to `target` under `root` and select it. */
  const reveal = useCallback(async (root: string, target: string, seq?: number) => {
    const path = chain(root, target);
    const open = [root, ...path.slice(0, -1)];
    for (const p of open) {
      await load(p);
      if (seq !== undefined && seq !== navSeqRef.current) return;
    }
    if (seq !== undefined && seq !== navSeqRef.current) return;
    setExpanded(new Set(open.map(norm)));
    setSelected(path.length ? path[path.length - 1] : root);
  }, [load]);

  // Fresh each time it opens: folders change between visits. Starts where the open folder is.
  useEffect(() => {
    if (!isOpen) return;
    setChildren(new Map());
    childrenRef.current = new Map();
    setExpanded(new Set());
    setSelected(null);
    let cancelled = false;
    const seq = ++navSeqRef.current;
    (async () => {
      const [root, drvRaw] = await Promise.all([nasLocalRoot(), api.folderTree().catch(() => [] as FolderNode[])]);
      const drv = Array.isArray(drvRaw) ? drvRaw : [];
      if (cancelled || seq !== navSeqRef.current) return;
      setNasRoot(root);
      setDrives(drv);
      const current = useAppStore.getState().folderPath;
      if (root && (!current || chain(root, current).length > 0 || norm(current) === norm(root))) {
        if (!current) {
          await load(root);
          if (cancelled || seq !== navSeqRef.current) return;
          const rootState = childrenRef.current.get(norm(root));
          if (rootState && typeof rootState === "object" && !Array.isArray(rootState)) {
            setSource("pc");
          } else {
            setSource("nas");
            setExpanded(new Set([norm(root)]));
            setSelected(root);
          }
        } else {
          setSource("nas");
          await reveal(root, current, seq);
        }
      } else {
        setSource("pc");
        const drive = current && drv.find(d => under(d.path, current));
        if (current && drive) {
          await reveal(drive.path, current, seq);
        } else if (current) {
          const normalized = current.replace(/\\/g, "/");
          const uncMatch = normalized.match(/^(\/\/[^/]+\/[^/]+)(\/.*)?$/);
          if (uncMatch) await reveal(uncMatch[1], normalized, seq);
          else setSelected(current);
        }
      }
      if (!cancelled && seq === navSeqRef.current) listRef.current?.focus();
    })();
    return () => { cancelled = true; navSeqRef.current++; };
  }, [isOpen, load, reveal]);

  /**
   * Go to a pinned folder: switch to whichever source holds it, then expand down to it.
   *
   * A favourite is a shortcut *into* the tree, not past it — landing on the folder with
   * its parents open is what lets browsing carry on from there, which is the whole point
   * of pinning a folder several levels down.
   */
  const jumpTo = useCallback(async (path: string) => {
    const seq = ++navSeqRef.current;
    if (nasRoot && under(nasRoot, path)) {
      setSource("nas");
      await reveal(nasRoot, path, seq);
    } else {
      const drive = (drives ?? []).find(d => under(d.path, path));
      setSource("pc");
      // No drive holds it — the NAS is offline, or the disk is gone. Still select it, so
      // Open works and the footer says which folder is meant.
      if (drive) await reveal(drive.path, path, seq);
      else setSelected(path);
    }
    if (seq === navSeqRef.current) listRef.current?.focus();
  }, [nasRoot, drives, reveal]);

  const roots: FolderNode[] = useMemo(() => {
    if (source === "nas" && nasRoot) return [{ path: nasRoot, name: baseName(nasRoot), images: -1, hasChildren: true }];
    if (source === "pc") return drives ?? [];
    return recentFolders.map(p => ({ path: p, name: baseName(p), images: -1, hasChildren: false }));
  }, [source, nasRoot, drives, recentFolders]);

  const rows: Row[] = useMemo(() => {
    const out: Row[] = [];
    const walk = (nodes: FolderNode[], depth: number) => {
      for (const node of nodes) {
        out.push({ node, depth });
        if (source !== "recent" && expanded.has(norm(node.path))) {
          const c = children.get(norm(node.path));
          if (Array.isArray(c)) walk(c, depth + 1);
        }
      }
    };
    walk(roots, 0);
    return out;
  }, [roots, expanded, children, source]);

  const toggle = useCallback(async (path: string) => {
    const key = norm(path);
    if (expanded.has(key)) {
      setExpanded(s => { const n = new Set(s); n.delete(key); return n; });
    } else {
      setExpanded(s => new Set(s).add(key));
      await load(path);
    }
  }, [expanded, load]);

  const openPath = useCallback((path: string) => {
    close();
    onOpen(path);
  }, [onOpen]);

  const browse = async () => {
    const picked = await openNative({ directory: true, multiple: false, defaultPath: selected || undefined });
    if (typeof picked === "string") openPath(picked);
  };

  // Keep the selected row in view as the keyboard moves it.
  useEffect(() => {
    if (!selected) return;
    listRef.current?.querySelector<HTMLElement>(`[data-path="${CSS.escape(norm(selected))}"]`)?.scrollIntoView?.({ block: "nearest" });
  }, [selected, rows]);

  const onKeyDown = (e: React.KeyboardEvent) => {
    const i = rows.findIndex(r => selected && norm(r.node.path) === norm(selected));
    const at = i >= 0 ? rows[i] : null;
    const move = (to: number) => { const r = rows[Math.max(0, Math.min(rows.length - 1, to))]; if (r) setSelected(r.node.path); };
    switch (e.key) {
      case "ArrowDown": e.preventDefault(); move(i + 1); break;
      case "ArrowUp": e.preventDefault(); move(i - 1); break;
      case "Home": e.preventDefault(); move(0); break;
      case "End": e.preventDefault(); move(rows.length - 1); break;
      case "ArrowRight":
        e.preventDefault();
        if (at && source !== "recent" && !expanded.has(norm(at.node.path))) toggle(at.node.path);
        else move(i + 1);
        break;
      case "ArrowLeft": {
        e.preventDefault();
        if (!at) break;
        if (expanded.has(norm(at.node.path))) { toggle(at.node.path); break; }
        // To the parent row: the nearest row above with less depth.
        for (let j = i - 1; j >= 0; j--) if (rows[j].depth < at.depth) { setSelected(rows[j].node.path); break; }
        break;
      }
      case "Enter": e.preventDefault(); if (selected) openPath(selected); break;
    }
  };

  if (!isOpen) return null;

  const sourceButton = (s: Source, label: string, icon: React.ReactNode, hint?: string) => (
    <button
      onClick={() => { navSeqRef.current++; setSource(s); setSelected(null); listRef.current?.focus(); }}
      title={hint}
      className={`flex items-center gap-2 w-full text-left px-3 py-2 rounded-xl text-[11px] font-bold transition-colors ${source === s ? "bg-blue-600/20 text-blue-300" : "text-neutral-400 hover:bg-white/5 hover:text-neutral-200"}`}
    >
      {icon} <span className="truncate">{label}</span>
    </button>
  );

  const childState = (path: string) => children.get(norm(path));
  const selectedIsFavorite = !!selected && favoriteFolders.some(f => norm(f) === norm(selected));
  const activeIdx = selected ? rows.findIndex(r => norm(r.node.path) === norm(selected)) : -1;
  const activeDescendantId = activeIdx >= 0 ? `open-folder-item-${activeIdx}` : undefined;

  return (
    <ModalLayout
      onClose={close}
      title="Open Folder"
      subtitle={source === "nas" ? "NAS · read through the server" : source === "pc" ? "This PC" : "Recent"}
      icon={<FolderOpen className="w-5 h-5 text-blue-400" />}
      maxWidthClass="max-w-3xl"
      heightClass="h-[min(640px,85vh)]"
      zClass="z-[110]"
      footer={
        <div className="p-4 border-t border-white/5 flex items-center gap-3 shrink-0">
          <div className="text-[10px] font-mono text-neutral-400 truncate flex-1" title={selected ?? ""}>
            {selected ?? "Select a folder"}
          </div>
          <button
            onClick={() => selected && toggleFavoriteFolder(selected)}
            disabled={!selected}
            aria-pressed={selectedIsFavorite}
            title={selectedIsFavorite ? "Remove from Favorites" : "Add to Favorites"}
            aria-label={selectedIsFavorite ? "Remove from Favorites" : "Add to Favorites"}
            className="w-8 h-8 shrink-0 flex items-center justify-center rounded-xl text-neutral-400 hover:bg-white/5 hover:text-amber-300 disabled:opacity-30 disabled:hover:bg-transparent"
          >
            <Star className={`w-4 h-4 ${selectedIsFavorite ? "fill-amber-400 text-amber-400" : ""}`} />
          </button>
          <label className="flex items-center gap-2 text-[11px] text-neutral-300 select-none shrink-0">
            <input type="checkbox" checked={recursive} onChange={e => setRecursive(e.target.checked)} className="accent-blue-600" />
            Include subfolders
          </label>
          <button onClick={browse} className="px-3 py-2 rounded-xl text-[11px] font-bold text-neutral-300 hover:bg-white/5 shrink-0">
            Browse…
          </button>
          <button
            onClick={() => selected && openPath(selected)}
            disabled={!selected}
            className="px-4 py-2 rounded-xl text-[11px] font-black bg-blue-600 hover:bg-blue-500 text-white disabled:opacity-40 shrink-0"
          >
            Open
          </button>
        </div>
      }
    >
      <div className="flex flex-1 min-h-0">
        <div className="w-44 shrink-0 min-h-0 border-r border-white/5 p-3 flex flex-col gap-1">
          {nasRoot && sourceButton("nas", "NAS", <HardDrive className="w-3.5 h-3.5 shrink-0" />, nasRoot)}
          {sourceButton("pc", "This PC", <Monitor className="w-3.5 h-3.5 shrink-0" />)}
          {sourceButton("recent", "Recent", <Clock className="w-3.5 h-3.5 shrink-0" />)}

          {favoriteFolders.length > 0 && (
            <>
              <div className="mt-2 px-3 text-[9px] font-black uppercase tracking-wider text-neutral-600 shrink-0">
                Favorites
              </div>
              <div className="min-h-0 overflow-y-auto flex flex-col gap-0.5">
                {favoriteFolders.map(path => (
                  <div
                    key={norm(path)}
                    className="group flex items-center rounded-xl text-neutral-400 hover:bg-white/5 hover:text-neutral-200"
                  >
                    <button
                      onClick={() => jumpTo(path)}
                      title={path}
                      className="flex items-center gap-2 flex-1 min-w-0 text-left pl-3 py-1.5"
                    >
                      <Star className="w-3.5 h-3.5 shrink-0 fill-amber-400 text-amber-400" />
                      {/* The parent too: a folder tree holds many `_Keep`s, and the name
                          alone would make the pins indistinguishable. */}
                      <span className="min-w-0">
                        <span className="block truncate text-[11px] font-bold">{baseName(path)}</span>
                        {parentName(path) && (
                          <span className="block truncate text-[9px] text-neutral-600">{parentName(path)}</span>
                        )}
                      </span>
                    </button>
                    <button
                      onClick={() => toggleFavoriteFolder(path)}
                      title="Remove from Favorites"
                      aria-label={`Remove ${baseName(path)} from Favorites`}
                      className="w-7 h-7 shrink-0 flex items-center justify-center rounded-lg text-neutral-600 hover:text-red-300 opacity-0 group-hover:opacity-100 focus:opacity-100 transition-opacity"
                    >
                      <X className="w-3 h-3" />
                    </button>
                  </div>
                ))}
              </div>
            </>
          )}
        </div>
        <div
          ref={listRef}
          tabIndex={0}
          onKeyDown={onKeyDown}
          role="tree"
          aria-label="Folders"
          aria-activedescendant={activeDescendantId}
          className="flex-1 min-w-0 overflow-y-auto p-2 outline-none"
        >
          {rows.length === 0 && (
            <div className="p-3 text-[11px] text-neutral-500">
              {source === "recent" ? "No recent folders." : drives === null ? "Loading…" : "Nothing here."}
            </div>
          )}
          {rows.map(({ node, depth }, idx) => {
            const key = norm(node.path);
            const isSel = !!selected && norm(selected) === key;
            const isExpanded = expanded.has(key);
            const state = childState(node.path);
            const expandable = source !== "recent" && (node.hasChildren || node.images < 0);
            return (
              <div key={key + ":" + depth}>
                <div
                  id={`open-folder-item-${idx}`}
                  data-path={key}
                  role="treeitem"
                  aria-level={depth + 1}
                  aria-selected={isSel}
                  aria-expanded={expandable ? isExpanded : undefined}
                  onClick={() => setSelected(node.path)}
                  onDoubleClick={() => openPath(node.path)}
                  className={`flex items-center gap-1.5 pr-3 py-1.5 rounded-lg cursor-default text-[12px] ${isSel ? "bg-blue-600/25 text-white" : "text-neutral-200 hover:bg-white/5"}`}
                  style={{ paddingLeft: 6 + depth * 16 }}
                  title={node.path}
                >
                  <button
                    onClick={e => { e.stopPropagation(); if (expandable) toggle(node.path); }}
                    tabIndex={-1}
                    aria-label={isExpanded ? "Collapse" : "Expand"}
                    className={`w-4 h-4 flex items-center justify-center shrink-0 ${expandable ? "text-neutral-400 hover:text-white" : "invisible"}`}
                  >
                    {state === "loading" ? <Loader2 className="w-3 h-3 animate-spin" /> : isExpanded ? <ChevronDown className="w-3.5 h-3.5" /> : <ChevronRight className="w-3.5 h-3.5" />}
                  </button>
                  <Folder className={`w-3.5 h-3.5 shrink-0 ${node.name.startsWith("_") ? "text-neutral-500" : "text-blue-400"}`} />
                  <span className={`truncate ${node.name.startsWith("_") ? "text-neutral-400" : ""}`}>{source === "recent" ? node.path : node.name}</span>
                  {node.images > 0 && (
                    <span className="ml-auto pl-3 text-[10px] font-mono text-neutral-500 shrink-0">{node.images.toLocaleString()}</span>
                  )}
                </div>
                {isExpanded && state && typeof state === "object" && !Array.isArray(state) && (
                  <div className="text-[10px] text-red-400 py-1" style={{ paddingLeft: 28 + depth * 16 }}>{state.error}</div>
                )}
              </div>
            );
          })}
        </div>
      </div>
    </ModalLayout>
  );
};
