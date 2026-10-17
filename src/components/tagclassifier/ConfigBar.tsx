import { useState } from "react";
import { Settings2, Save, Trash2, Upload, Download, Check, X } from "lucide-react";
import { ICON_BTN, ICON_BTN_DANGER } from "../ui/tokens";
import { useEscapeLayer } from "../ui";

interface ConfigBarProps {
  activePreset: string;
  presets: string[];
  onLoad: (name: string) => void;
  /** Save the current rules as the preset `name`. */
  onSavePreset: (name: string) => void;
  onDeletePreset: () => void;
  onImportConfig: () => void;
  onExportConfig: () => void;
}

/**
 * Config controls for the modal header: preset selector + save/delete, and JSON
 * import/export. Replaces the old dedicated PresetBar row in the rules sidebar and the
 * footer's "Backup Config" button, both of which cost a full row for a handful of controls.
 */
export const ConfigBar = ({
  activePreset, presets, onLoad, onSavePreset, onDeletePreset, onImportConfig, onExportConfig,
}: ConfigBarProps) => {
  // The preset's name is typed here, in place. It used to be the browser's own prompt() box:
  // unlike every other dialog in the app, and out of reach of its Escape handling.
  const [naming, setNaming] = useState<string | null>(null);
  useEscapeLayer(() => setNaming(null), naming !== null);
  const commit = () => {
    const name = naming?.trim();
    if (name) onSavePreset(name);
    setNaming(null);
  };

  return (
    <div className="flex items-center gap-1 min-w-0">
      <div className="flex items-center gap-1 h-6 max-lg:h-11 px-1.5 bg-neutral-950 border border-white/10 rounded-md focus-within:border-blue-500/50 transition-colors min-w-0">
        <Settings2 className="w-3 h-3 text-blue-400 shrink-0" />
        <select
          className="bg-transparent text-[9.5px] font-black uppercase tracking-wide text-neutral-200 outline-none cursor-pointer hover:text-white transition-colors max-w-[8rem] truncate"
          value={activePreset}
          onChange={(e) => onLoad(e.target.value)}
          aria-label="Preset configuration"
        >
          <option value="default" className="bg-[#0c0b17] text-neutral-200">Default</option>
          {presets.map(p => <option key={p} value={p} className="bg-[#0c0b17] text-neutral-200">{p.toUpperCase()}</option>)}
        </select>
      </div>

      {naming === null ? (
        <button
          onClick={() => setNaming(activePreset !== 'default' ? activePreset : '')}
          className={ICON_BTN}
          title="Save current rules as a preset"
          aria-label="Save preset"
        >
          <Save className="w-3.5 h-3.5" />
        </button>
      ) : (
        <form onSubmit={e => { e.preventDefault(); commit(); }} className="flex items-center gap-1">
          <input
            autoFocus
            value={naming}
            onChange={e => setNaming(e.target.value)}
            onFocus={e => e.currentTarget.select()}
            placeholder="Preset name"
            aria-label="Preset name"
            className="h-6 max-lg:h-11 w-28 px-1.5 bg-neutral-950 border border-blue-500/50 rounded-md text-[10px] text-neutral-200 outline-none"
          />
          <button type="submit" disabled={!naming.trim()} className={`${ICON_BTN} disabled:opacity-40`} title="Save preset (Enter)" aria-label="Save preset">
            <Check className="w-3.5 h-3.5" />
          </button>
          <button type="button" onClick={() => setNaming(null)} className={ICON_BTN} title="Cancel (Esc)" aria-label="Cancel">
            <X className="w-3.5 h-3.5" />
          </button>
        </form>
      )}
      {activePreset !== 'default' && naming === null && (
        <button onClick={onDeletePreset} className={ICON_BTN_DANGER} title={`Delete preset '${activePreset}'`} aria-label="Delete preset">
          <Trash2 className="w-3.5 h-3.5" />
        </button>
      )}

      <span className="w-px h-4 bg-white/10 mx-0.5 shrink-0" aria-hidden="true" />

      <button onClick={onImportConfig} className={ICON_BTN} title="Import rules from a JSON file" aria-label="Import configuration JSON">
        <Upload className="w-3.5 h-3.5" />
      </button>
      <button onClick={onExportConfig} className={ICON_BTN} title="Export rules to a JSON file" aria-label="Export configuration JSON">
        <Download className="w-3.5 h-3.5" />
      </button>
    </div>
  );
};
