import { useEffect, useState } from "react";
import { HardDrive, Loader2 } from "lucide-react";
import { api } from "../api";

interface NasSettingsProps {
  showToast: (msg: string, type: "success" | "error" | "info") => void;
}

/**
 * Settings section for the NAS feed server (`nas-feed/`): its address and access token, kept in
 * the OS keychain. "Move to NAS" in the image menu sends images there.
 */
export const NasSettings = ({ showToast }: NasSettingsProps) => {
  const [url, setUrl] = useState("");
  const [token, setToken] = useState("");
  const [saved, setSaved] = useState({ url: "", token: "" });
  const [testing, setTesting] = useState(false);
  const [status, setStatus] = useState<{ ok: boolean; text: string } | null>(null);

  useEffect(() => {
    api.nasLoadConfig()
      .then(c => { setUrl(c.url); setToken(c.token); setSaved(c); })
      .catch(() => {});
  }, []);

  const dirty = url.trim().replace(/\/+$/, "") !== saved.url || token.trim() !== saved.token;

  const save = async () => {
    const config = { url: url.trim().replace(/\/+$/, ""), token: token.trim() };
    try {
      await api.nasSaveConfig(config);
      setSaved(config);
      setUrl(config.url);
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
      const roots = await api.nasRoots();
      setStatus({ ok: true, text: `Connected — ${roots.join(", ")}` });
    } catch (e) {
      setStatus({ ok: false, text: String(e) });
    } finally {
      setTesting(false);
    }
  };

  const input = "bg-neutral-950 border border-white/5 rounded-xl px-3 py-2 text-[11px] font-mono text-blue-400 w-56 focus:border-blue-500 focus:ring-4 focus:ring-blue-500/10 transition-all";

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
          value={url}
          onChange={e => setUrl(e.target.value)}
          placeholder="http://192.168.50.48:4882"
          spellCheck={false}
          className={input}
        />
      </div>
      <div className="flex items-center justify-between gap-3">
        <span className="text-[10px] font-black uppercase tracking-widest text-neutral-500">Access token</span>
        <input
          type="password"
          value={token}
          onChange={e => setToken(e.target.value)}
          placeholder="FEED_TOKEN on the server"
          autoComplete="off"
          className={input}
        />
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
          disabled={testing || !url.trim()}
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
