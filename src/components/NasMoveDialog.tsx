import { useEffect, useMemo, useState } from "react";
import { create } from "zustand";
import { listen } from "@tauri-apps/api/event";
import { ChevronLeft, Folder, FolderPlus, HardDrive, Loader2 } from "lucide-react";
import { api } from "../api";
import { useAppStore } from "../store/useAppStore";
import { ModalLayout, ProgressBar } from "./ui";

/** Which images the dialog is open for. Anything can open it with `openNasMove(paths)`. */
const useNasMove = create<{ paths: string[] | null }>(() => ({ paths: null }));
export const openNasMove = (paths: string[]) => useNasMove.setState({ paths });
const closeNasMove = () => useNasMove.setState({ paths: null });

const LAST_FOLDER_KEY = "cv_nas_folder";
const DELETE_LOCAL_KEY = "cv_nas_delete_local";

const readPref = (key: string): string | null => {
  try { return localStorage.getItem(key); } catch { return null; }
};
const writePref = (key: string, value: string) => {
  try { localStorage.setItem(key, value); } catch { /* private mode: not remembered */ }
};

/** The server's own path spelling decides the separator for a folder made below `parent`. */
const joinServerPath = (parent: string, name: string) => {
  const sep = parent.includes("\\") && !parent.includes("/") ? "\\" : "/";
  return parent.replace(/[\\/]+$/, "") + sep + name;
};
const parentOf = (p: string) => {
  const clean = p.replace(/[\\/]+$/, "");
  const parent = clean.replace(/[\\/][^\\/]*$/, "");
  if (/^[A-Za-z]:$/.test(parent)) return parent + "/";
  if (!parent && p.startsWith("/")) return "/";
  return parent;
};
const baseName = (p: string) => p.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || p;
const normFolder = (p: string) => {
  const s = p.replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
  return s === "" && p.replace(/\\/g, "/").startsWith("/") ? "/" : s;
};
const isUnderRoot = (p: string, root: string) => {
  const pNorm = normFolder(p);
  const normRoot = normFolder(root);
  if (!normRoot) return false;
  return normRoot === "/" ? pNorm.startsWith("/") : (pNorm === normRoot || pNorm.startsWith(normRoot + "/"));
};
const INVALID_FOLDER_CHARS = /[<>:"/\\|?*\x00-\x1f]/;
const validateFolderName = (name: string): string | null => {
  if (name === "." || name === ".." || name.startsWith(".") || name.startsWith("_")) {
    return "Folder names can't be . or .. or start with . or _";
  }
  if (INVALID_FOLDER_CHARS.test(name)) {
    return 'Folder names can\'t contain < > : " / \\ | ? * or control characters';
  }
  return null;
};

interface NasMoveDialogProps {
  showToast: (msg: string, type: "success" | "error" | "info") => void;
}

/**
 * "Move to NAS": pick a folder on the NAS feed server and send the images there. Each local
 * file is removed only after the server confirms it received all of it, and the moved images
 * leave the listing here.
 */
export const NasMoveDialog = ({ showToast }: NasMoveDialogProps) => {
  const paths = useNasMove(s => s.paths);
  const [roots, setRoots] = useState<string[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [folder, setFolder] = useState<string | null>(null);
  const [subfolders, setSubfolders] = useState<{ path: string; name: string }[]>([]);
  const [loadingFolders, setLoadingFolders] = useState(false);
  const [newName, setNewName] = useState("");
  const [deleteLocal, setDeleteLocal] = useState(() => readPref(DELETE_LOCAL_KEY) !== "0");
  const [progress, setProgress] = useState<{ done: number; total: number } | null>(null);

  // Connect when opened, and start in the folder used last if it is still on the server.
  useEffect(() => {
    if (!paths) return;
    setRoots(null); setError(null); setFolder(null); setProgress(null); setNewName("");
    let cancelled = false;
    api.nasRoots()
      .then(r => {
        if (cancelled) return;
        setRoots(r);
        const last = readPref(LAST_FOLDER_KEY);
        const underRoot = last && r.some(root => isUnderRoot(last, root));
        setFolder(underRoot ? last : r[0] ?? null);
      })
      .catch(e => { if (!cancelled) setError(String(e)); });
    return () => { cancelled = true; };
  }, [paths]);

  useEffect(() => {
    if (!folder) return;
    let cancelled = false;
    setLoadingFolders(true);
    api.nasSubfolders(folder)
      // A folder typed in as new doesn't exist yet: it simply has no subfolders.
      .then(list => { if (!cancelled) setSubfolders(list); })
      .catch(() => { if (!cancelled) setSubfolders([]); })
      .finally(() => { if (!cancelled) setLoadingFolders(false); });
    return () => { cancelled = true; };
  }, [folder]);

  useEffect(() => {
    if (!paths) return;
    const unlisten = listen<{ done: number; total: number }>("nas-move-progress", e => setProgress(e.payload));
    return () => { unlisten.then(f => f()); };
  }, [paths]);

  const root = useMemo(() => {
    if (!folder || !roots) return null;
    return roots.find(r => isUnderRoot(folder, r)) ?? null;
  }, [folder, roots]);
  const atRoot = !!root && !!folder && normFolder(folder) === normFolder(root);
  const busy = progress !== null;

  if (!paths) return null;
  const close = () => { if (!busy) closeNasMove(); };

  const enterNew = () => {
    const name = newName.trim();
    if (!folder || !name) return;
    const err = validateFolderName(name);
    if (err) {
      showToast(err, "error");
      return;
    }
    setFolder(joinServerPath(folder, name));
    setNewName("");
  };

  const start = async () => {
    if (!folder) return;
    let targetFolder = folder;
    const pendingName = newName.trim();
    if (pendingName) {
      const err = validateFolderName(pendingName);
      if (err) {
        showToast(err, "error");
        return;
      }
      targetFolder = joinServerPath(folder, pendingName);
      setFolder(targetFolder);
      setNewName("");
    }
    writePref(LAST_FOLDER_KEY, targetFolder);
    writePref(DELETE_LOCAL_KEY, deleteLocal ? "1" : "0");
    setProgress({ done: 0, total: paths.length });
    try {
      const result = await api.nasMove(paths, targetFolder, deleteLocal);
      if (deleteLocal && result.moved.length > 0) {
        // Out of the listing here: the files are gone from this machine.
        const gone = new Set(result.moved.map(m => m.from.replace(/\\/g, "/").toLowerCase()));
        const state = useAppStore.getState();
        const indices = state.images
          .map((img, i) => (gone.has(img.path.replace(/\\/g, "/").toLowerCase()) ? i : -1))
          .filter(i => i >= 0);
        if (indices.length > 0) state.removeImages(indices);
        if (state.checkedIndices.length > 0) state.clearChecks();
      }
      const verb = deleteLocal ? "Moved" : "Copied";
      const where = baseName(targetFolder);
      if (result.failed.length === 0) {
        showToast(`${verb} ${result.moved.length} image(s) to NAS/${where}`, "success");
      } else {
        const notTried = paths.length - result.moved.length - result.failed.length;
        showToast(
          `${verb} ${result.moved.length} of ${paths.length} to NAS/${where}` +
          ` — ${result.failed[0].error}` +
          (result.failed.length > 1 ? ` (+${result.failed.length - 1} more)` : "") +
          (notTried > 0 ? `; ${notTried} not tried` : ""),
          "error",
        );
      }
      closeNasMove();
    } catch (e) {
      showToast(`Move to NAS failed: ${e}`, "error");
    } finally {
      setProgress(null);
    }
  };

  return (
    <ModalLayout
      onClose={close}
      title="Move to NAS"
      subtitle={`${paths.length} image${paths.length === 1 ? "" : "s"}`}
      icon={<HardDrive className="w-5 h-5 text-blue-400" />}
      closeOnBackdrop={!busy}
      zClass="z-[110]"
      footer={
        <div className="p-4 border-t border-white/5 flex items-center gap-3 shrink-0">
          <label className="flex items-center gap-2 text-[11px] text-neutral-300 mr-auto select-none">
            <input
              type="checkbox"
              checked={deleteLocal}
              disabled={busy}
              onChange={e => setDeleteLocal(e.target.checked)}
              className="accent-blue-600"
            />
            Remove from this PC after upload
          </label>
          <button
            onClick={close}
            disabled={busy}
            className="px-4 py-2 rounded-xl text-[11px] font-bold text-neutral-300 hover:bg-white/5 disabled:opacity-40"
          >
            Cancel
          </button>
          <button
            onClick={start}
            disabled={busy || !folder || !!error}
            className="px-4 py-2 rounded-xl text-[11px] font-black bg-blue-600 hover:bg-blue-500 text-white disabled:opacity-40 flex items-center gap-2"
          >
            {busy && <Loader2 className="w-3.5 h-3.5 animate-spin" />}
            {deleteLocal ? "Move" : "Copy"} {paths.length} here
          </button>
        </div>
      }
    >
      <div className="p-4 flex flex-col gap-3 min-h-[280px]">
        {error ? (
          <div className="text-[12px] text-red-400 leading-relaxed">
            {error}
            <p className="text-neutral-500 mt-2">Set the server address and password in Settings → NAS Server.</p>
          </div>
        ) : !roots || !folder ? (
          <div className="flex items-center gap-2 text-[12px] text-neutral-400">
            <Loader2 className="w-4 h-4 animate-spin" /> Connecting to the NAS…
          </div>
        ) : (
          <>
            <div className="flex items-center gap-2">
              <button
                onClick={() => setFolder(parentOf(folder))}
                disabled={atRoot || busy}
                aria-label="Up one folder"
                className="p-1.5 rounded-lg hover:bg-white/5 disabled:opacity-30"
              >
                <ChevronLeft className="w-4 h-4" />
              </button>
              <div className="text-[11px] font-mono text-neutral-300 truncate flex-1" title={folder}>{folder}</div>
              {roots.length > 1 && (
                <select
                  value={root ?? ""}
                  onChange={e => setFolder(e.target.value)}
                  disabled={busy}
                  className="bg-solid-active border border-white/10 rounded-lg text-[11px] px-2 py-1"
                >
                  {roots.map(r => <option key={r} value={r}>{baseName(r)}</option>)}
                </select>
              )}
            </div>

            <div className="flex-1 min-h-[160px] max-h-[300px] overflow-y-auto rounded-xl border border-white/5 bg-black/20">
              {loadingFolders ? (
                <div className="p-3 text-[11px] text-neutral-500">Loading…</div>
              ) : subfolders.length === 0 ? (
                <div className="p-3 text-[11px] text-neutral-500">No subfolders — images go into this folder.</div>
              ) : (
                subfolders.map(f => (
                  <button
                    key={f.path}
                    onClick={() => setFolder(f.path)}
                    disabled={busy}
                    className="flex items-center gap-2 w-full text-left px-3 py-2 text-[12px] text-neutral-200 hover:bg-blue-600/20"
                  >
                    <Folder className="w-3.5 h-3.5 text-blue-400 shrink-0" /> {f.name}
                  </button>
                ))
              )}
            </div>

            <div className="flex items-center gap-2">
              <FolderPlus className="w-4 h-4 text-neutral-500 shrink-0" />
              <input
                value={newName}
                onChange={e => setNewName(e.target.value)}
                onKeyDown={e => { if (e.key === "Enter") enterNew(); }}
                disabled={busy}
                placeholder="New folder here"
                className="flex-1 bg-solid-active border border-white/10 rounded-lg text-[12px] px-2 py-1.5"
              />
              <button
                onClick={enterNew}
                disabled={busy || !newName.trim()}
                className="px-3 py-1.5 rounded-lg text-[11px] font-bold bg-white/5 hover:bg-white/10 disabled:opacity-40"
              >
                Open
              </button>
            </div>

            {progress && (
              <div className="flex flex-col gap-1">
                <ProgressBar current={progress.done} total={progress.total} />
                <div className="text-[10px] text-neutral-500">{progress.done} / {progress.total}</div>
              </div>
            )}
          </>
        )}
      </div>
    </ModalLayout>
  );
};
