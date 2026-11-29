import { useEffect, useState } from "react";
import { FolderOpen, HardDrive, Loader2 } from "lucide-react";
import { open } from "@tauri-apps/plugin-dialog";
import { api, NasConfig, refreshNasMapping } from "../api";

interface NasSettingsProps {
  showToast: (msg: string, type: "success" | "error" | "info") => void;
  onDirtyChange?: (dirty: boolean) => void;
}

const EMPTY: NasConfig = { url: "", token: "", localRoot: "", remoteRoot: "" };

/** The settings as they will be stored: trimmed, no trailing slashes, forward slashes locally. */
const tidy = (c: NasConfig): NasConfig => ({
  url: c.url.trim().replace(/\/+$/, ""),
  token: c.token.trim(),
  localRoot: c.localRoot.trim().replace(/\\/g, "/").replace(/\/+$/, ""),
  remoteRoot: c.remoteRoot.trim().replace(/\/+$/, ""),
});

const same = (a: NasConfig, b: NasConfig) =>
  a.url === b.url && a.token === b.token && a.localRoot === b.localRoot && a.remoteRoot === b.remoteRoot;

/**
 * Settings section for the NAS feed server (`nas-feed/`), kept in the OS keychain: its address
 * and password ("Move to NAS" in the image menu sends images there), and optionally which
 * folder of this PC is the server's folder through a network drive — folders opened below it
 * get their listing, prompts, sizes, thumbnails and change notices from the server instead of
 * pulling every original through the drive.
 */
export const NasSettings = ({ showToast, onDirtyChange }: NasSettingsProps) => {
  const [form, setForm] = useState<NasConfig>(EMPTY);
  const [saved, setSaved] = useState<NasConfig>(EMPTY);
  const [roots, setRoots] = useState<string[]>([]);
  const [testing, setTesting] = useState(false);
  const [status, setStatus] = useState<{ ok: boolean; text: string } | null>(null);

  useEffect(() => {
    api.nasLoadConfig()
      .then(c => { const t = tidy({ ...EMPTY, ...c }); setForm(t); setSaved(t); })
      .catch(() => {});
  }, []);

  const set = (k: keyof NasConfig) => (v: string) => setForm(f => ({ ...f, [k]: v }));
  const dirty = !same(tidy(form), saved);

  useEffect(() => {
    onDirtyChange?.(dirty);
  }, [dirty, onDirtyChange]);

  const save = async () => {
    const config = tidy(form);
    if (config.url && !/^https?:\/\//i.test(config.url)) {
      showToast("Server address must start with http:// or https://", "error");
      return false;
    }
    if (!!config.localRoot !== !!config.remoteRoot) {
      showToast("Set both folders of the mapping, or neither", "error");
      return false;
    }
    try {
      await api.nasSaveConfig(config);
      await refreshNasMapping();
      setSaved(config);
      setForm(config);
      return true;
    } catch (e) {
      showToast(`Couldn't save the NAS settings: ${e}`, "error");
      return false;
    }
  };

  const test = async () => {
    if (dirty && !(await save())) return;
    setTesting(true);
    setStatus(null);
    try {
      const r = await api.nasRoots();
      setRoots(r);
      setStatus({ ok: true, text: `Connected — ${r.join(", ")}` });
    } catch (e) {
      setStatus({ ok: false, text: String(e) });
    } finally {
      setTesting(false);
    }
  };

  const browse = async () => {
    const picked = await open({ directory: true, multiple: false, defaultPath: form.localRoot || undefined });
    if (typeof picked === "string") set("localRoot")(picked.replace(/\\/g, "/"));
  };

  const input = "bg-solid-base border border-white/5 rounded-xl px-3 py-2 text-[11px] font-mono text-blue-400 w-56 focus:border-blue-500 focus:ring-4 focus:ring-blue-500/10 transition-all";
  const remoteChoices = Array.from(new Set([...roots, ...(form.remoteRoot ? [form.remoteRoot] : [])]));

  return (
    <div className="space-y-4 pt-6 border-t border-white/5">
      <h4 className="text-[10px] font-black uppercase tracking-[0.2em] text-blue-500 flex items-center gap-2">
        <HardDrive className="w-3 h-3" /> NAS Server
      </h4>
      <p className="text-[8px] text-neutral-500 italic leading-relaxed uppercase">
        The standalone mobile feed (nas-feed). "Move to NAS" in the image menu uploads there.
      </p>
      <div className="flex items-center justify-between gap-3">
        <span className="text-[10px] font-black uppercase tracking-widest text-neutral-500">Address</span>
        <input
          value={form.url}
          onChange={e => set("url")(e.target.value)}
          placeholder="http://192.168.50.48:4882"
          spellCheck={false}
          className={input}
        />
      </div>
      <div className="flex items-center justify-between gap-3">
        <span className="text-[10px] font-black uppercase tracking-widest text-neutral-500">Password</span>
        <input
          type="password"
          value={form.token}
          onChange={e => set("token")(e.target.value)}
          placeholder="FEED_PASSWORD on the server"
          autoComplete="off"
          className={input}
        />
      </div>

      <div className="space-y-1">
        <span className="text-[10px] font-black uppercase tracking-widest text-neutral-500 block">NAS folder on this PC</span>
        <p className="text-[8px] text-neutral-500 italic leading-relaxed uppercase">
          A network drive showing the server's folder. Folders opened below it are read through the server — fast, and new files show at once.
        </p>
        <div className="flex items-center gap-2 pt-1">
          <input
            value={form.localRoot}
            onChange={e => set("localRoot")(e.target.value)}
            placeholder="Z:/home/Photos/comfy"
            spellCheck={false}
            className={`${input} flex-1 w-auto`}
          />
          <button
            onClick={browse}
            aria-label="Choose the folder"
            className="p-2 rounded-lg bg-white/5 hover:bg-white/10 text-neutral-300"
          >
            <FolderOpen className="w-3.5 h-3.5" />
          </button>
        </div>
      </div>
      <div className="flex items-center justify-between gap-3">
        <span className="text-[10px] font-black uppercase tracking-widest text-neutral-500">Same folder on the server</span>
        {remoteChoices.length > 0 ? (
          <select
            value={form.remoteRoot}
            onChange={e => set("remoteRoot")(e.target.value)}
            className={input}
          >
            <option value="">(none)</option>
            {remoteChoices.map(r => <option key={r} value={r}>{r}</option>)}
          </select>
        ) : (
          <input
            value={form.remoteRoot}
            onChange={e => set("remoteRoot")(e.target.value)}
            placeholder="/images (Test connection lists them)"
            spellCheck={false}
            className={input}
          />
        )}
      </div>

      <div className="flex items-center justify-end gap-3">
        {dirty && (
          <button
            onClick={() => save().then(ok => ok && showToast("NAS settings saved", "success"))}
            className="text-[9px] font-black uppercase tracking-widest px-3 py-1.5 rounded-lg bg-white/5 hover:bg-white/10 text-neutral-200"
          >
            Save
          </button>
        )}
        <button
          onClick={test}
          disabled={testing || !form.url.trim()}
          className="text-[9px] font-black uppercase tracking-widest px-3 py-1.5 rounded-lg bg-blue-600 hover:bg-blue-500 text-white disabled:opacity-40 flex items-center gap-1.5"
        >
          {testing && <Loader2 className="w-3 h-3 animate-spin" />} Test connection
        </button>
      </div>
      {status && (
        <p className={`text-[10px] leading-relaxed break-all ${status.ok ? "text-emerald-400" : "text-red-400"}`}>{status.text}</p>
      )}
    </div>
  );
};
