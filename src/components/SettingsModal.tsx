import { X, Keyboard, History, Zap, Smartphone, Link, Plus, Trash2, ShieldAlert, FileSearch, FolderTree, KeyRound } from "lucide-react";
import { Shortcuts, DEFAULT_SHORTCUTS, DEFAULT_NSFW_TAGS, SortMethod, useAppStore, sharedRecentFolders } from "../store/useAppStore";
import { api } from "../api";
import { open, confirm } from "@tauri-apps/plugin-dialog";
import { useState, useEffect } from "react";
import { useShallow } from "zustand/react/shallow";
import { useEscapeLayer, isTextEntry } from "./ui";
import { NasSettings } from "./NasSettings";

/** How a stored shortcut key reads in the editor: the space bar is otherwise a blank box. */
const keyLabel = (key: string) => (key === ' ' ? 'Space' : key);

/** Keys that never make sense as a bare shortcut: they navigate focus or are only modifiers. */
const UNASSIGNABLE = new Set(['Tab', 'Escape', 'Shift', 'Control', 'Alt', 'Meta', 'CapsLock', 'ContextMenu', 'Unidentified']);

const sameTags = (a: string[], b: string[]) => a.length === b.length && a.every((t, i) => t === b[i]);

interface SettingsModalProps {
  show: boolean;
  onClose: () => void;
  shortcuts: Shortcuts;
  setShortcuts: (s: Shortcuts) => void;
  twitterSettings: any;
  setTwitterSettings: (s: any) => void;
  folderPath: string | null;
  sortMethod: string;
  recursive: boolean;
  setImages: (images: any[]) => void;
  showToast: (msg: string, type: "success" | "error" | "info") => void;
}

export const SettingsModal = ({
  show,
  onClose,
  shortcuts,
  setShortcuts,
  twitterSettings,
  setTwitterSettings,
  folderPath,
  sortMethod,
  recursive,
  setImages,
  showToast,
}: SettingsModalProps) => {
  // Mounted the whole time the app runs: subscribed to everything, it re-rendered on every change.
  const {
    imageCacheSize, setImageCacheSize, mobileServerSettings, setMobileServerSettings,
    graphMetadataFallback, setGraphMetadataFallback,
  } = useAppStore(useShallow(s => ({
    imageCacheSize: s.imageCacheSize, setImageCacheSize: s.setImageCacheSize,
    mobileServerSettings: s.mobileServerSettings, setMobileServerSettings: s.setMobileServerSettings,
    graphMetadataFallback: s.graphMetadataFallback, setGraphMetadataFallback: s.setGraphMetadataFallback,
  })));
  const [localIp, setLocalIp] = useState<string | null>(null);

  // Twitter/X credentials live in the OS keychain, not in the persisted store.
  const [twitterSecrets, setTwitterSecrets] = useState({ apiKey: '', apiSecret: '', accessToken: '', accessSecret: '' });

  // Raw text buffer for the NSFW keyword editor. Binding the textarea to the parsed array
  // would strip a trailing comma on every keystroke and re-sync the mobile server per
  // character; instead we edit raw text and commit (parse + store) only on blur.
  const [nsfwText, setNsfwText] = useState('');

  // The same raw-text treatment for the other free-text fields. "Phrases to Pick" re-joined its
  // parsed list on every keystroke, so a typed comma (and the space after it) vanished and the
  // next phrase was glued onto the previous one. The port was committed per keystroke: typing
  // 5000 restarted the mobile server on 5, 50 and 500 first, and clearing the box snapped it
  // back to 4882 mid-edit.
  const [phrasesText, setPhrasesText] = useState('');
  const [portText, setPortText] = useState('');

  // Seed the buffers from the store each time the modal opens (and on external resets).
  useEffect(() => {
    if (show) {
      setNsfwText((mobileServerSettings.nsfwTags || []).join(', '));
      setPhrasesText(twitterSettings.phrasesToPick.join(', '));
      setPortText(String(mobileServerSettings.port));
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [show]);

  // Each commit reads the store fresh (closing commits all three in one go, and each must build
  // on the one before) and is a no-op when nothing changed: every settings write re-syncs the
  // mobile server, and the close button commits again right after the field's own blur did.
  const commitNsfwTags = () => {
    const current = useAppStore.getState().mobileServerSettings;
    const tags = nsfwText.split(',').map(s => s.trim().toLowerCase()).filter(Boolean);
    const unique = Array.from(new Set(tags));
    if (!sameTags(unique, current.nsfwTags || [])) {
      setMobileServerSettings({ ...current, nsfwTags: unique });
    }
    setNsfwText(unique.join(', '));
  };

  const commitPhrases = () => {
    const current = useAppStore.getState().twitterSettings;
    const phrases = phrasesText.split(',').map(s => s.trim()).filter(Boolean);
    if (!sameTags(phrases, current.phrasesToPick)) {
      setTwitterSettings({ ...current, phrasesToPick: phrases });
    }
    setPhrasesText(phrases.join(', '));
  };

  const commitPort = () => {
    const current = useAppStore.getState().mobileServerSettings;
    const port = Number(portText.trim());
    if (!portText.trim() || !Number.isInteger(port) || port < 1 || port > 65535) {
      if (portText.trim() !== String(current.port)) {
        showToast(`"${portText}" is not a port number (1–65535); keeping ${current.port}`, "error");
      }
      setPortText(String(current.port));
      return;
    }
    if (port !== current.port) setMobileServerSettings({ ...current, port });
    setPortText(String(port));
  };

  /** Close, keeping whatever is still being typed: a field's blur cannot be relied on once it unmounts. */
  const handleClose = () => {
    commitNsfwTags();
    commitPhrases();
    commitPort();
    onClose();
  };

  // Esc in a field ends the edit (blur commits it); Esc anywhere else closes the dialog.
  useEscapeLayer(() => {
    const el = document.activeElement as HTMLElement | null;
    if (isTextEntry(el)) el?.blur();
    else handleClose();
  }, show);

  useEffect(() => {
    if (show && mobileServerSettings.enabled) {
      api.getLocalIp().then(ip => setLocalIp(ip)).catch(() => setLocalIp(null));
    }
  }, [show, mobileServerSettings.enabled]);

  // The mobile password is in the OS keychain; only whether there is one comes back here.
  const [passwordSet, setPasswordSet] = useState<boolean | null>(null);
  const [passwordText, setPasswordText] = useState('');
  useEffect(() => {
    if (show) {
      setPasswordText('');
      api.mobilePasswordSet().then(setPasswordSet).catch(() => setPasswordSet(null));
    }
  }, [show]);

  const savePassword = async () => {
    if (!passwordText) return;
    try {
      await api.setMobilePassword(passwordText);
      setPasswordSet(true);
      setPasswordText('');
      showToast("Mobile password saved — phones sign in once with it", "success");
    } catch (e: any) {
      showToast(`Could not save the password: ${e}`, "error");
    }
  };

  const removePassword = async () => {
    if (!(await confirm("Remove the mobile password? The server is then open to anyone who can reach it."))) return;
    try {
      await api.setMobilePassword('');
      setPasswordSet(false);
      showToast("Mobile password removed", "info");
    } catch (e: any) {
      showToast(`Could not remove the password: ${e}`, "error");
    }
  };

  useEffect(() => {
    if (show) {
      // Merged over blanks: a missing entry (or no keychain answer at all) left a null here,
      // and the inputs below then threw on render and blanked the whole window.
      api.loadTwitterSecrets()
        .then(s => setTwitterSecrets(prev => ({ ...prev, ...(s ?? {}) })))
        .catch(() => {});
    }
  }, [show]);

  if (!show) return null;

  const mobileUrl = `http://${localIp || 'loading...'}:${mobileServerSettings.port}`;

  // Bindings the viewer cannot honour as shown. A key bound twice only runs the action the
  // viewer checks first (this order mirrors the shortcut handler in App.tsx); a bare R used to
  // reload instead, and now replaces reload for whatever it is assigned to.
  const SHORTCUT_PRIORITY: (keyof Shortcuts)[] = ['next', 'prev', 'delete', 'keep', 'batch', 'peaking', 'compare', 'check', 'twitter', 'random', 'search'];
  const shortcutNotes: Partial<Record<keyof Shortcuts, string>> = {};
  const boundTo = new Map<string, keyof Shortcuts>();
  for (const action of SHORTCUT_PRIORITY) {
    const k = (shortcuts[action] || '').toLowerCase();
    if (!k) continue;
    const first = boundTo.get(k);
    if (first) shortcutNotes[action] = `Same key as "${first}", which takes it`;
    else boundTo.set(k, action);
    if (k === 'r' && !shortcutNotes[action]) shortcutNotes[action] = 'R no longer reloads while this is set';
  }

  const handleAddAuthorizedFolder = async () => {
    const selected = await open({ directory: true, multiple: false });
    if (selected && typeof selected === 'string') {
        const currentFolders = mobileServerSettings.authorizedFolders || [];
        if (!currentFolders.includes(selected)) {
            setMobileServerSettings({
                ...mobileServerSettings,
                authorizedFolders: [...currentFolders, selected]
            });
            showToast(`Indexing folder in background: ${selected}`, "info");
            api.indexFolder(selected)
                .then(() => showToast(`Successfully indexed library folder: ${selected}`, "success"))
                .catch(e => showToast(`Failed to index folder: ${e}`, "error"));
        }
    }
  };

  const handleRemoveAuthorizedFolder = (path: string) => {
    const currentFolders = mobileServerSettings.authorizedFolders || [];
    setMobileServerSettings({
        ...mobileServerSettings,
        authorizedFolders: currentFolders.filter(f => f !== path)
    });
  };

  return (
    <div
      className="fixed inset-0 z-50 bg-black/80 backdrop-blur-md flex items-center justify-center p-10 animate-in fade-in duration-300"
      onMouseDown={(e) => { if (e.target === e.currentTarget) handleClose(); }}
    >
      <div className="bg-neutral-900 border border-white/10 rounded-3xl w-full max-w-md shadow-2xl overflow-hidden">
        <div className="p-6 border-b border-white/5 flex items-center justify-between">
          <div className="flex items-center gap-3 font-black uppercase tracking-widest text-sm text-white text-left">
            <Keyboard className="w-5 h-5 text-blue-500" /> Settings
          </div>
          <button onClick={handleClose} title="Close (Esc)" aria-label="Close settings" className="p-2 hover:bg-white/5 rounded-full transition-colors">
            <X className="w-5 h-5" />
          </button>
        </div>
        
        <div className="p-8 space-y-6 max-h-[70vh] overflow-y-auto scrollbar-thin">
          {/* Its own section: similarity search, Danbooru search and "Search Library Folders" all
              need these, and they used to sit inside Mobile Connectivity, where nobody without a
              phone setup would look. */}
          <div className="space-y-4">
            <div className="flex items-center justify-between">
              <h4 className="text-[10px] font-black uppercase tracking-[0.2em] text-blue-500 flex items-center gap-2"><FolderTree className="w-3 h-3" /> Library Folders</h4>
              <button
                onClick={handleAddAuthorizedFolder}
                title="Add a folder"
                aria-label="Add library folder"
                className="p-1.5 bg-blue-600/10 hover:bg-blue-600/20 text-blue-500 rounded-lg transition-all"
              >
                <Plus className="w-3 h-3" />
              </button>
            </div>
            <p className="text-[8px] text-neutral-500 italic leading-relaxed uppercase">
              Folders indexed as one library: Find Similar Images, Danbooru search and Search Library Folders look through them, and the mobile server shares them.
            </p>
            <div className="space-y-1.5">
              {(mobileServerSettings.authorizedFolders || []).map(folder => (
                <div key={folder} className="flex items-center justify-between gap-2 p-2 bg-black/20 border border-white/5 rounded-xl group">
                  <span className="text-[9px] text-neutral-400 truncate flex-1" title={folder}>{folder}</span>
                  <button
                    onClick={() => handleRemoveAuthorizedFolder(folder)}
                    title="Remove this folder"
                    aria-label={`Remove ${folder}`}
                    className="p-1 text-neutral-600 hover:text-red-500 opacity-0 group-hover:opacity-100 focus:opacity-100 transition-all"
                  >
                    <Trash2 className="w-3 h-3" />
                  </button>
                </div>
              ))}
              {(!mobileServerSettings.authorizedFolders || mobileServerSettings.authorizedFolders.length === 0) && (
                <p className="text-[8px] text-neutral-600 italic">No library folders yet — add the folders your images live in.</p>
              )}
            </div>
          </div>

          <div className="space-y-4 pt-6 border-t border-white/5">
            <h4 className="text-[10px] font-black uppercase tracking-[0.2em] text-blue-500 flex items-center gap-2"><Zap className="w-3 h-3" /> Performance</h4>
            <div className="flex items-center justify-between group">
              <div className="space-y-1">
                <span className="text-[10px] font-black uppercase tracking-widest text-neutral-300 group-hover:text-white block">Image Cache Range</span>
                <p className="text-[8px] text-neutral-500 italic leading-relaxed uppercase">Number of images to pre-cache forward/backward.</p>
              </div>
              <div className="flex items-center gap-3">
                <input 
                  type="range" min="1" max="20" step="1"
                  value={imageCacheSize} 
                  onChange={e => setImageCacheSize(parseInt(e.target.value))}
                  className="w-24 accent-blue-500 h-1 bg-neutral-950 rounded-lg appearance-none cursor-pointer"
                />
                <span className="text-[11px] font-mono text-blue-400 w-4 text-center">{imageCacheSize}</span>
              </div>
            </div>
          </div>

          <div className="space-y-4 pt-6 border-t border-white/5">
            <h4 className="text-[10px] font-black uppercase tracking-[0.2em] text-blue-500 flex items-center gap-2"><FileSearch className="w-3 h-3" /> Metadata Reading</h4>
            <label className="flex items-start justify-between gap-4 group cursor-pointer">
              <div className="space-y-1">
                <span className="text-[10px] font-black uppercase tracking-widest text-neutral-300 group-hover:text-white block">Read From Workflow Graph</span>
                <p className="text-[8px] text-neutral-500 italic leading-relaxed uppercase">
                  The Image Saver block is always read first. This also reads the embedded ComfyUI graph — as the only source for images saved by a plain SaveImage node, and to fill fields the block left empty. Prompts come from the sampler's positive/negative wiring, not from node titles.
                </p>
                <p className="text-[8px] text-neutral-600 italic leading-relaxed uppercase">
                  Off: only the Image Saver block is read, so images saved without one show nothing. The graph describes wiring rather than the run, so a queue-driven or enhanced prompt may not match what was rendered.
                </p>
              </div>
              <input
                type="checkbox"
                checked={graphMetadataFallback}
                onChange={e => setGraphMetadataFallback(e.target.checked)}
                className="w-4 h-4 mt-1 shrink-0 accent-blue-600 rounded bg-neutral-950 border-white/5 cursor-pointer"
              />
            </label>
            <p className="text-[8px] text-amber-500/70 italic leading-relaxed uppercase">
              Applies to newly indexed images. Press R to reload and re-index a folder that was already scanned.
            </p>
          </div>

          <div className="space-y-4 pt-6 border-t border-white/5">
            <h4 className="text-[10px] font-black uppercase tracking-[0.2em] text-red-500 flex items-center gap-2"><ShieldAlert className="w-3 h-3" /> Content Filter (NSFW)</h4>
            <p className="text-[8px] text-neutral-500 italic leading-relaxed uppercase">
              Keywords used by the viewer's "Move NSFW" action and the mobile SFW mode. Matched as whole words (plurals included) against each image's positive prompt and filename.
            </p>
            <textarea
              value={nsfwText}
              onChange={e => setNsfwText(e.target.value)}
              onBlur={commitNsfwTags}
              className="w-full h-24 bg-neutral-950 border border-white/5 rounded-xl p-3 text-[11px] font-mono focus:outline-none focus:border-red-500/50 resize-none scrollbar-thin"
              placeholder="sex, nipple, penis, pussy, ..."
            />
            <p className="text-[8px] text-neutral-600 italic">Changes apply when you click away from the box.</p>
            <button
              onClick={() => {
                setNsfwText(DEFAULT_NSFW_TAGS.join(', '));
                setMobileServerSettings({ ...mobileServerSettings, nsfwTags: DEFAULT_NSFW_TAGS });
              }}
              className="text-[8px] font-black uppercase text-neutral-500 hover:text-neutral-300 underline underline-offset-4"
            >
              Reset to default list
            </button>
          </div>

          <div className="space-y-4 pt-6 border-t border-white/5">
            <h4 className="text-[10px] font-black uppercase tracking-[0.2em] text-blue-500 flex items-center gap-2"><Smartphone className="w-3 h-3" /> Mobile Connectivity</h4>
            <div className="flex items-center justify-between group">
              <div className="space-y-1">
                <span className="text-[10px] font-black uppercase tracking-widest text-neutral-300 group-hover:text-white block">Enable Server</span>
                <p className="text-[8px] text-neutral-500 italic leading-relaxed uppercase">Start mobile web interface server.</p>
              </div>
              <input 
                type="checkbox" 
                checked={mobileServerSettings.enabled} 
                onChange={e => setMobileServerSettings({...mobileServerSettings, enabled: e.target.checked})}
                className="w-4 h-4 accent-blue-600 cursor-pointer"
              />
            </div>
            <div className="flex items-center justify-between group">
              <span className="text-[10px] font-black uppercase tracking-widest text-neutral-500">Server Port</span>
              <input
                type="number" min={1} max={65535}
                value={portText}
                onChange={e => setPortText(e.target.value)}
                onBlur={commitPort}
                onKeyDown={e => { if (e.key === 'Enter') e.currentTarget.blur(); }}
                title="Applied when you leave the box or press Enter"
                className="bg-neutral-950 border border-white/5 rounded-xl px-4 py-2 text-center text-[11px] font-mono text-blue-400 w-24 focus:border-blue-500 focus:ring-4 focus:ring-blue-500/10 transition-all"
              />
            </div>
            <label className="flex items-center justify-between group cursor-pointer">
              <div className="space-y-1">
                <span className="text-[10px] font-black uppercase tracking-widest text-neutral-500 group-hover:text-neutral-300">Restrict to this PC</span>
                <p className="text-[8px] text-neutral-500 italic leading-relaxed uppercase">Only allow access from this computer (Localhost).</p>
              </div>
              <input
                type="checkbox"
                checked={mobileServerSettings.localOnly}
                onChange={e => setMobileServerSettings({...mobileServerSettings, localOnly: e.target.checked})}
                className="w-4 h-4 accent-blue-600"
              />
            </label>
            <label className="flex items-center justify-between group cursor-pointer">
              <div className="space-y-1">
                <span className="text-[10px] font-black uppercase tracking-widest text-neutral-500 group-hover:text-neutral-300">Share recent folders</span>
                <p className="text-[8px] text-neutral-500 italic leading-relaxed uppercase">Besides the library folders, also serve the folders you recently opened here.</p>
              </div>
              <input
                type="checkbox"
                checked={mobileServerSettings.shareRecentFolders !== false}
                onChange={e => setMobileServerSettings({...mobileServerSettings, shareRecentFolders: e.target.checked})}
                className="w-4 h-4 accent-blue-600"
              />
            </label>

            <div className="space-y-2">
              <div className="flex items-center justify-between">
                <span className="text-[10px] font-black uppercase tracking-widest text-neutral-500 flex items-center gap-1.5"><KeyRound className="w-3 h-3" /> Password</span>
                <span className={`text-[8px] font-black uppercase tracking-widest ${passwordSet ? 'text-emerald-500' : 'text-neutral-600'}`}>
                  {passwordSet == null ? '…' : passwordSet ? 'Set' : 'None'}
                </span>
              </div>
              <div className="flex items-center gap-2">
                <input
                  type="password"
                  autoComplete="new-password"
                  value={passwordText}
                  onChange={e => setPasswordText(e.target.value)}
                  onKeyDown={e => { if (e.key === 'Enter') savePassword(); }}
                  placeholder={passwordSet ? 'New password' : 'Password for phones'}
                  aria-label="Mobile server password"
                  className="flex-1 min-w-0 bg-neutral-950 border border-white/5 rounded-xl px-3 py-2 text-[11px] focus:outline-none focus:border-blue-500/50"
                />
                <button
                  onClick={savePassword}
                  disabled={!passwordText}
                  className="px-3 py-2 bg-blue-600/10 hover:bg-blue-600 disabled:opacity-40 disabled:hover:bg-blue-600/10 border border-blue-500/20 rounded-xl text-[9px] font-black uppercase tracking-widest text-blue-400 hover:text-white transition-all"
                >
                  Save
                </button>
                {passwordSet && (
                  <button
                    onClick={removePassword}
                    title="Remove the password"
                    aria-label="Remove the mobile password"
                    className="p-2 text-neutral-600 hover:text-red-500 transition-colors"
                  >
                    <Trash2 className="w-3.5 h-3.5" />
                  </button>
                )}
              </div>
              <p className="text-[8px] text-neutral-500 italic leading-relaxed uppercase">
                Kept in the OS keychain. A phone signs in once; changing it signs every phone out.
              </p>
              {mobileServerSettings.enabled && !mobileServerSettings.localOnly && passwordSet === false && (
                <p className="text-[8px] text-amber-500/90 italic leading-relaxed uppercase p-2 bg-amber-500/5 border border-amber-500/15 rounded-lg">
                  Open to the network: anyone who can reach this PC can browse these images, and trash them — in _Trash, for good. Set a password.
                </p>
              )}
            </div>

            {mobileServerSettings.enabled && (
              <div className="mt-4 p-4 bg-blue-600/10 border border-blue-500/20 rounded-2xl space-y-2 animate-in slide-in-from-top-2 duration-300">
                <div className="flex items-center justify-between">
                    <div className="flex items-center gap-2 text-blue-400">
                        <Link className="w-3 h-3" />
                        <span className="text-[10px] font-black uppercase tracking-widest">Access URL</span>
                    </div>
                    <button 
                        onClick={() => {
                            const { recentFolders } = useAppStore.getState();
                            api.updateMobileServer(
                                { ...mobileServerSettings, authorizedFolders: mobileServerSettings.authorizedFolders || [] },
                                sharedRecentFolders(mobileServerSettings, recentFolders)
                            ).then(() => showToast("Manual sync success", "success"))
                              .catch(e => showToast(`Sync failed: ${e}`, "error"));
                        }}
                        className="text-[8px] font-black uppercase text-blue-500 hover:text-blue-400 underline underline-offset-4"
                    >
                        Force Sync
                    </button>
                </div>
                <div className="flex items-center justify-between gap-4">
                  <code className="text-[11px] font-mono text-white bg-black/40 px-3 py-1.5 rounded-lg flex-1 truncate select-all">
                    {mobileServerSettings.localOnly ? `http://localhost:${mobileServerSettings.port}` : mobileUrl}
                  </code>
                </div>
                <p className="text-[8px] text-neutral-500 italic uppercase">
                  {mobileServerSettings.localOnly ? "Accessible only on this PC." : "Open this address on your mobile device browser."}
                </p>
              </div>
            )}
          </div>

          <NasSettings showToast={showToast} />

          <div className="space-y-4 pt-6 border-t border-white/5">
            <h4 className="text-[10px] font-black uppercase tracking-[0.2em] text-blue-500">Keyboard Shortcuts</h4>
            <p className="text-[8px] text-neutral-500 italic leading-relaxed uppercase">Click a box, then press the key. Tab moves on, Esc stops editing.</p>
            {(Object.keys(shortcuts) as (keyof Shortcuts)[]).map(key => (
              <div key={key} className="space-y-1">
                <div className="flex items-center justify-between group">
                  <span className="text-[10px] font-black uppercase tracking-widest text-neutral-500 group-hover:text-neutral-300">{key}</span>
                  <input
                    value={keyLabel(shortcuts[key])}
                    onKeyDown={e => {
                      // Tab and Esc keep their jobs (move on / stop editing) instead of being
                      // recorded as the shortcut, and a key held with Ctrl/Alt/Meta would never
                      // fire: the viewer leaves modified keys to the system.
                      if (UNASSIGNABLE.has(e.key) || e.ctrlKey || e.altKey || e.metaKey) return;
                      e.preventDefault();
                      const newShortcuts = {...shortcuts, [key]: e.key};
                      setShortcuts(newShortcuts);
                    }}
                    readOnly
                    aria-label={`Shortcut for ${key}`}
                    className={`bg-neutral-950 border rounded-xl px-4 py-2 text-center text-[11px] font-mono text-blue-400 w-32 focus:border-blue-500 focus:ring-4 focus:ring-blue-500/10 transition-all cursor-default ${shortcutNotes[key] ? 'border-amber-500/40' : 'border-white/5'}`}
                  />
                </div>
                {shortcutNotes[key] && (
                  <p className="text-[8px] text-amber-500/80 italic uppercase text-right">{shortcutNotes[key]}</p>
                )}
              </div>
            ))}
          </div>

          <div className="space-y-4 pt-6 border-t border-white/5">
            <h4 className="text-[10px] font-black uppercase tracking-[0.2em] text-blue-500">Twitter (X) Integration</h4>
            <p className="text-[9px] text-neutral-500 italic mb-4 leading-relaxed">
                Leave API keys empty to use the **Clipboard + Browser** method.
                Fill them in for **Standard API Direct Upload**.
                Keys are stored securely in your OS keychain (Windows Credential Manager), not in plain text.
            </p>
            <div className="grid grid-cols-2 gap-3">
              <div className="space-y-2">
                <label className="text-[8px] font-black uppercase text-neutral-600 block tracking-widest">API Key</label>
                <input type="password" autoComplete="off" value={twitterSecrets.apiKey} onChange={e => setTwitterSecrets({...twitterSecrets, apiKey: e.target.value})} className="w-full bg-neutral-950 border border-white/5 rounded-xl px-3 py-2 text-[10px] focus:outline-none focus:border-blue-500/50" />
              </div>
              <div className="space-y-2">
                <label className="text-[8px] font-black uppercase text-neutral-600 block tracking-widest">API Secret</label>
                <input type="password" autoComplete="off" value={twitterSecrets.apiSecret} onChange={e => setTwitterSecrets({...twitterSecrets, apiSecret: e.target.value})} className="w-full bg-neutral-950 border border-white/5 rounded-xl px-3 py-2 text-[10px] focus:outline-none focus:border-blue-500/50" />
              </div>
              <div className="space-y-2">
                <label className="text-[8px] font-black uppercase text-neutral-600 block tracking-widest">Access Token</label>
                <input type="password" autoComplete="off" value={twitterSecrets.accessToken} onChange={e => setTwitterSecrets({...twitterSecrets, accessToken: e.target.value})} className="w-full bg-neutral-950 border border-white/5 rounded-xl px-3 py-2 text-[10px] focus:outline-none focus:border-blue-500/50" />
              </div>
              <div className="space-y-2">
                <label className="text-[8px] font-black uppercase text-neutral-600 block tracking-widest">Access Secret</label>
                <input type="password" autoComplete="off" value={twitterSecrets.accessSecret} onChange={e => setTwitterSecrets({...twitterSecrets, accessSecret: e.target.value})} className="w-full bg-neutral-950 border border-white/5 rounded-xl px-3 py-2 text-[10px] focus:outline-none focus:border-blue-500/50" />
              </div>
            </div>
            <button
              onClick={async () => {
                try {
                  await api.saveTwitterSecrets(twitterSecrets);
                  const cleared = !twitterSecrets.apiKey && !twitterSecrets.apiSecret && !twitterSecrets.accessToken && !twitterSecrets.accessSecret;
                  showToast(cleared ? "API keys cleared from secure storage" : "API keys saved to secure storage", "success");
                } catch (e: any) {
                  showToast(`Failed to save keys: ${e}`, "error");
                }
              }}
              className="w-full py-2.5 bg-blue-950/10 hover:bg-blue-600 border border-blue-500/20 hover:border-blue-500 rounded-xl text-[10px] font-black uppercase tracking-widest text-blue-500 hover:text-white transition-all"
            >
              Save Keys to Secure Storage
            </button>
            <div className="space-y-3 pt-2">
              <label className="text-[9px] font-bold uppercase text-neutral-500">Post Template</label>
              <textarea 
                value={twitterSettings.template} 
                onChange={e => setTwitterSettings({...twitterSettings, template: e.target.value})}
                className="w-full h-24 bg-neutral-950 border border-white/5 rounded-xl p-3 text-[11px] focus:outline-none focus:border-blue-500/50 resize-none scrollbar-thin"
                placeholder="{phrases} #AIart"
              />
              <p className="text-[8px] text-neutral-600 italic">Use {"{phrases}"} to insert picked tags.</p>
            </div>
            <div className="space-y-3">
              <label className="text-[9px] font-bold uppercase text-neutral-500">Phrases to Pick (Comma separated)</label>
              <input
                type="text"
                value={phrasesText}
                onChange={e => setPhrasesText(e.target.value)}
                onBlur={commitPhrases}
                className="w-full bg-neutral-950 border border-white/5 rounded-xl px-4 py-2 text-[11px] focus:outline-none focus:border-blue-500/50"
              />
            </div>
            <label className="flex items-center justify-between group cursor-pointer">
              <span className="text-[10px] font-black uppercase tracking-widest text-neutral-500 group-hover:text-neutral-300">Auto-copy Image</span>
              <input 
                type="checkbox" 
                checked={twitterSettings.autoCopyImage} 
                onChange={e => setTwitterSettings({...twitterSettings, autoCopyImage: e.target.checked})}
                className="w-4 h-4 accent-blue-600"
              />
            </label>
          </div>

          <div className="space-y-4 pt-6 border-t border-white/5">
            <h4 className="text-[10px] font-black uppercase tracking-[0.2em] text-red-500">Database Management</h4>
            <p className="text-[9px] text-neutral-500 italic leading-relaxed">
                If search results are incorrect or performance is lagging, you can sync/index your Library Folders or reset the entire indexing database.
            </p>

            <button 
                onClick={async () => {
                    const folders = mobileServerSettings.authorizedFolders || [];
                    if (folders.length === 0) {
                        showToast("No library folders yet — add them at the top of Settings.", "info");
                        return;
                    }
                    showToast("Indexing all library folders in background...", "info");
                    for (const folder of folders) {
                        api.indexFolder(folder)
                            .then(() => showToast(`Finished indexing: ${folder}`, "success"))
                            .catch(e => showToast(`Indexing failed for ${folder}: ${e}`, "error"));
                    }
                }}
                className="w-full py-3 bg-blue-950/10 hover:bg-blue-600 border border-blue-500/20 hover:border-blue-500 rounded-2xl text-[10px] font-black uppercase tracking-widest text-blue-500 hover:text-white transition-all flex items-center justify-center gap-2 mb-3 shadow-md"
            >
                <History className="w-3.5 h-3.5" /> Index & Sync Library Folders
            </button>

            <button 
                onClick={async () => {
                    if (await confirm("Are you sure you want to CLEAR the entire image database? This will trigger full re-indexing of all folders.")) {
                        try {
                            await api.clearDatabase();
                            if (folderPath) {
                                showToast("Database Initialized. Full re-indexing current folder...", "success");
                                const result = await api.scanDirectory(folderPath, sortMethod as SortMethod, recursive, true);
                                setImages(result.images);
                            } else {
                                showToast("Database Initialized.", "success");
                            }
                        } catch (e: any) {
                            showToast(`Failed to clear DB: ${e}`, "error");
                        }
                    }
                }}
                className="w-full py-3 bg-red-950/10 hover:bg-red-600 border border-red-500/20 hover:border-red-500 rounded-2xl text-[10px] font-black uppercase tracking-widest text-red-500 hover:text-white transition-all flex items-center justify-center gap-2 shadow-md"
            >
                <History className="w-3.5 h-3.5" /> Initialize & Rebuild Database
            </button>
          </div>

          <button onClick={() => { setShortcuts(DEFAULT_SHORTCUTS); showToast('Shortcuts Reset', 'info'); }} className="w-full py-3 bg-white/5 hover:bg-neutral-800 rounded-2xl text-[10px] font-black uppercase tracking-widest text-neutral-500 hover:text-neutral-300 transition-all">Reset Shortcuts to Default</button>
        </div>
      </div>
    </div>
  );
};
