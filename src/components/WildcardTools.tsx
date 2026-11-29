import { useState, useEffect, useRef, useMemo } from "react";
import { api } from "../api";
import { listen } from "@tauri-apps/api/event";
import { open, save } from "@tauri-apps/plugin-dialog";
import { Wand2, ListFilter, LayoutGrid, FilePlus, FolderPlus, Play, RefreshCw, PanelRight, Trash2, FileUp } from "lucide-react";
import { useToast } from "./Toast";
import { TagRefiner } from "./TagRefiner";
import { useAppStore, FilterState, RuleCatalog, TagDictStatus, TagFacts } from "../store/useAppStore";
import { withFilterDefaults } from "../store/slices/workshopSlice";
import { splitLines, splitCommaOrNewline, splitPromptTags, uniqueMerge } from "./wildcardtools/utils";
import { MergeFilterModal } from "./wildcardtools/MergeFilterModal";
import { InputRail, InputTab } from "./wildcardtools/InputRail";
import { TargetImagesPanel } from "./wildcardtools/TargetImagesPanel";
import { TextPromptsPanel } from "./wildcardtools/TextPromptsPanel";
import { CleaningBaseCard } from "./wildcardtools/CleaningBaseCard";
import { WorkshopSettings } from "./wildcardtools/WorkshopSettings";
import { ExclusionFiltersSection } from "./wildcardtools/ExclusionFiltersSection";
import { TagRulesSection } from "./wildcardtools/TagRulesSection";
import { WorkshopResults } from "./wildcardtools/WorkshopResults";
import { WorkshopBatchPanel } from "./wildcardtools/WorkshopBatchPanel";
import { orderResults } from "./wildcardtools/resultOrder";
import { tagExclusionReason } from "./wildcardtools/filterState";
import { ToolShell, ICON_BTN, BAR_BTN, BAR_BTN_GHOST, SEGMENT, SEGMENT_BTN } from "./ui";

/**
 * Whether this session has already tried to fetch the tag dictionary on its own.
 *
 * Module scope rather than a ref, so closing and reopening the Workshop on a machine with
 * no network does not re-attempt the ~3.5 MB download every time. The Install button in
 * the Tag rules section is always there for a manual retry.
 */
let dictAutoInstallTried = false;

interface WildcardToolsProps {
  onClose: () => void;
  images: any[];
  currentIndex: number;
  batchRange: [number, number] | null;
}

export const WildcardTools = ({ onClose, images, currentIndex, batchRange }: WildcardToolsProps) => {
  const [workshopMode, setWorkshopMode] = useState<'interactive' | 'batch'>('interactive');
  const [inputTab, setInputTab] = useState<InputTab>('images');
  const [isResultsOpen, setIsResultsOpen] = useState(true);
  const [threshold, setThreshold] = useState(0.5);
  // The backend always returns source order; `orderedResults` is the presentation
  // permutation, so changing the sort reorders on the spot instead of regenerating.
  const [results, setResults] = useState<string[]>([]);
  const [loading, setLoading] = useState(false);
  const [progress, setProgress] = useState(0);
  const [textInput, setTextInput] = useState("");
  const [comparisonText, setComparisonText] = useState("");

  const targetPaths = useAppStore(state => state.workshopTargetPaths);
  const setTargetPaths = useAppStore(state => state.setWorkshopTargetPaths);
  const filter = useAppStore(state => state.workshopFilter);
  const setFilter = useAppStore(state => state.setWorkshopFilter);

  const [comparisonPath, setComparisonPath] = useState<string | null>(null);
  const [showFilters, setShowFilters] = useState(false);
  const [recursive, setRecursive] = useState(false);

  const [showRefiner, setShowRefiner] = useState(false);
  const [tagCounts, setTagCounts] = useState<Record<string, number>>({});
  const [scanningTags, setScanningTags] = useState(false);
  const [mergeTarget, setMergeTarget] = useState<keyof FilterState | null>(null);
  const isLoaded = useRef(false);

  // Tag dictionary: the by-kind rules and everything they need to explain themselves.
  const [showTagRules, setShowTagRules] = useState(false);
  const [dictStatus, setDictStatus] = useState<TagDictStatus | null>(null);
  const [ruleCatalog, setRuleCatalog] = useState<RuleCatalog | null>(null);
  const [tagFacts, setTagFacts] = useState<Record<string, TagFacts>>({});
  const [downloadingDict, setDownloadingDict] = useState(false);
  const [pruningLists, setPruningLists] = useState(false);

  const orderedResults = useMemo(
    () => orderResults(results, filter.result_order, filter.order_seed),
    [results, filter.result_order, filter.order_seed],
  );

  // Sorted tag universe for the exclusion picker (case-preserved so entries match filter.rs).
  const inputTags = useMemo(
    () => Array.from(new Set(Object.keys(tagCounts))).sort(),
    [tagCounts]
  );

  const normalizePath = (p: string) => p.replace(/\\/g, '/');
  const inputSig = useMemo(
    () => `${targetPaths.map(normalizePath).join('\0')}\n${textInput}`,
    [targetPaths, textInput]
  );
  const lastScannedSigRef = useRef<string | null>(null);


  const { showToast } = useToast();
  const targetPathsRef = useRef(targetPaths);
  const comparisonPathRef = useRef(comparisonPath);
  const recursiveRef = useRef(recursive);

  useEffect(() => { targetPathsRef.current = targetPaths; }, [targetPaths]);
  useEffect(() => { comparisonPathRef.current = comparisonPath; }, [comparisonPath]);
  useEffect(() => { recursiveRef.current = recursive; }, [recursive]);

  // The filter itself is the app store's, and is persisted in unified `settings.json`.
  const loadSettings = async () => {
    try {
      const s = typeof api?.getSettings === "function" ? await api.getSettings() : null;
      const savedThreshold = s?.workshop?.threshold;
      const savedRecursive = s?.workshop?.recursive;
      if (savedThreshold != null) setThreshold(savedThreshold);
      if (savedRecursive != null) setRecursive(savedRecursive);

      const current = useAppStore.getState().workshopFilter;
      const hasSaved =
        useAppStore.getState().workshopFilterSavedAt > 0 ||
        Boolean(
          s?.workshop &&
          (s.workshop.filterSavedAt > 0 ||
            s.workshop.filter.exact_match?.length ||
            s.workshop.filter.partial_match?.length ||
            s.workshop.filter.exceptions?.length ||
            s.workshop.filter.simple_exclusions?.length)
        );
      if (!hasSaved) {
          // A filter never set on this machine starts from the hand-kept default_*.txt lists.
          const files = [
            { key: 'exact_match', name: 'default_exact_exclusion.txt' },
            { key: 'partial_match', name: 'default_partial_exclusion.txt' },
            { key: 'exceptions', name: 'default_exception_exclusion.txt' }
          ];

          const loadedFilter = withFilterDefaults(current);
          for (const file of files) {
            try {
              const content = await api.readFilterFile(file.name);
              if (content) {
                (loadedFilter as any)[file.key] = splitCommaOrNewline(content);
              }
            } catch (e) {}
          }
          setFilter(loadedFilter);
      } else if (Object.keys(withFilterDefaults(current)).some(k => !(k in current))) {
          // Stored before some of today's fields existed: fill them in, keep everything else.
          setFilter(withFilterDefaults(current));
      }
      isLoaded.current = true;
    } catch (e) {
      console.error("Failed to load settings", e);
      isLoaded.current = true;
    }
  };

  const saveSettings = async () => {
    if (!isLoaded.current || typeof api?.patchSettings !== "function") return;
    try {
      await api.patchSettings({ workshop: { threshold, recursive } });
    } catch (e) {
      console.warn("Failed to save workshop settings", e);
    }
  };

  useEffect(() => {
    loadSettings();
    // Status and catalog are cheap and rule ids come from Rust, so the UI never
    // hard-codes one the backend might rename.
    //
    // The by-kind rules are on out of the box — `DEFAULT_TAG_RULES` switches six categories
    // and six identity groups on — but every one of them is inert without the dictionary
    // they read, so on a machine that has never installed it the whole section reads as off
    // and a run applies none of them. Fetch it once in the background when it is missing,
    // which is what makes the defaults mean anything on a fresh install.
    api.tagDictStatus()
      .then(status => {
        setDictStatus(status);
        if (!status.installed) autoInstallDictionary();
      })
      .catch(() => {});
    api.tagRuleCatalog().then(setRuleCatalog).catch(() => {});

    const unlistenProgress = listen('workshop-progress', (event: any) => {
        const val = event.payload;
        if (typeof val === 'number') {
            setProgress(val);
        }
    });

    const unlistenDrop = listen('tauri://drag-drop', async (event: any) => {
      // Check if the wildcard modal is currently in the DOM
      const modal = document.querySelector('[data-wildcard-modal]');
      if (!modal) return;

      const payload = event.payload as any;
      const paths = payload.paths as string[];
      // A drop onto the Cleaning base card sets the base image; anywhere else it adds targets.
      // `position` is in physical pixels relative to the webview.
      const zone = document.querySelector('[data-base-drop]');
      const pos = payload.position as { x: number; y: number } | undefined;
      if (zone && pos && paths && paths.length > 0) {
        const r = zone.getBoundingClientRect();
        const x = pos.x / window.devicePixelRatio, y = pos.y / window.devicePixelRatio;
        if (x >= r.left && x <= r.right && y >= r.top && y <= r.bottom) {
          const image = paths.find(p => /\.(png|jpe?g|webp)$/i.test(p));
          if (image) {
            setComparisonPath(normalizePath(image));
            showToast(`Base image: ${image.split(/[\\/]/).pop()}`, 'success');
          } else {
            showToast('Drop an image file (png, jpg, webp) to use as the base', 'info');
          }
          return;
        }
      }
      if (paths && paths.length > 0) {
        const addedCount = await addPathsRecursive(paths);
        if (addedCount > 0) {
          showToast(`Added ${addedCount} files to Workshop`, 'success');
        }
      }
    });

    return () => {
        unlistenProgress.then(f => f());
        unlistenDrop.then(f => f());
    };
  }, []);

  // Save settings whenever relevant values change (the filter saves itself; see loadSettings)
  useEffect(() => {
    saveSettings();
  }, [threshold, recursive]);

  // Re-read the dictionary's verdict whenever the input tag universe changes, so every
  // rule count on screen is about the tags this run would actually see.
  useEffect(() => {
    if (!dictStatus?.installed) return;
    refreshTagFacts(inputTags);
  }, [inputTags, dictStatus?.installed, dictStatus?.updatedAt]);

  const handleMerge = (newTags: string[]) => {
    if (!mergeTarget) return;
    const currentList = filter[mergeTarget] as string[];
    const combined = uniqueMerge(currentList, newTags);
    setFilter({ ...filter, [mergeTarget]: (combined as any) });
    showToast(`Merged ${newTags.length} tags`, 'success');
  };

  const handleImportFromViewer = () => {
    let pathsToAdd: string[] = [];
    if (batchRange) {
      pathsToAdd = images.slice(batchRange[0], batchRange[1] + 1).map(img => normalizePath(img.path));
    } else if (images[currentIndex]) {
      pathsToAdd = [normalizePath(images[currentIndex].path)];
    }

    if (pathsToAdd.length > 0) {
        const uniqueNew = uniqueMerge(targetPaths.map(normalizePath), pathsToAdd);
        setTargetPaths(uniqueNew);
        showToast(`Imported ${pathsToAdd.length} images from viewer`, 'success');
    } else {
        showToast("No images to import", 'info');
    }
  };

  const addPathsRecursive = async (paths: string[]) => {
    let totalAdded = 0;
    const newPaths: string[] = [];

    try {
        const result = await api.scanPaths(paths, recursiveRef.current);
        if (result && Array.isArray(result)) {
            const imgPaths = result.map((img: any) => normalizePath(img.path));
            newPaths.push(...imgPaths);
        }
    } catch (e) {
        console.error("Batch scan error:", e);
    }

    if (newPaths.length > 0) {
        const currentNorm = targetPathsRef.current.map(normalizePath);
        const uniqueNew = uniqueMerge(currentNorm, newPaths);
        totalAdded = uniqueNew.length - currentNorm.length;
        setTargetPaths(uniqueNew);
    }
    return totalAdded;
  };

  const handleAddFiles = async () => {
    const selected = await open({
      multiple: true,
      filters: [{ name: 'Images', extensions: ['png', 'jpg', 'jpeg', 'webp'] }]
    });
    if (selected && Array.isArray(selected)) {
      const addedCount = await addPathsRecursive(selected);
      if (addedCount > 0) showToast(`Added ${addedCount} files`, 'success');
    }
  };

  const pickComparisonPath = async () => {
    const selected = await open({
      multiple: false,
      filters: [{ name: 'Images', extensions: ['png', 'jpg', 'jpeg', 'webp'] }]
    });
    if (selected && typeof selected === 'string') setComparisonPath(normalizePath(selected));
  };

  const handleAddFolder = async () => {
    const selected = await open({ directory: true, multiple: false });
    if (selected && typeof selected === 'string') {
      const addedCount = await addPathsRecursive([selected]);
      if (addedCount > 0) showToast(`Added ${addedCount} files from folder`, 'success');
    }
  };

  const runWorkshop = async () => {
    setLoading(true);
    setProgress(0);
    try {
      const prompts = splitLines(textInput);
      const comparisonPrompts = splitCommaOrNewline(comparisonText);

      if (targetPaths.length === 0 && prompts.length === 0) {
        showToast("No input (images or text) provided", "error");
        return;
      }

      let res: string[] = [];
      if (comparisonPath || comparisonPrompts.length > 0) {
          res = await api.compareTags({
              targetPaths,
              targetPrompts: prompts,
              comparisonPaths: comparisonPath ? [comparisonPath] : [],
              comparisonPrompts,
              threshold,
              filter
          });
      } else {
          res = await api.generateWildcards({
            paths: targetPaths,
            prompts,
            threshold,
            filter
          });
      }

      setResults(res);
      showToast(`Workshop complete: ${res.length} items`, "success");
    } catch (e: any) {
      showToast(e.toString(), "error");
    } finally {
      setLoading(false);
      setProgress(0);
    }
  };

  const handleLoadTextFile = async () => {
    try {
        const selected = await open({
            multiple: false,
            filters: [{ name: 'Text', extensions: ['txt'] }]
        });
        if (selected && typeof selected === 'string') {
            const { readTextFile } = await import("@tauri-apps/plugin-fs");
            const text = await readTextFile(selected);
            setTextInput(prev => prev ? prev + "\n" + text : text);
            showToast("Loaded prompts from file", "success");
        }
    } catch (e: any) {
        showToast("Check file permissions or try manual copy-paste", "info");
    }
  };

  /**
   * Every tag the current input contains, with occurrence counts.
   *
   * Backed by a command over the image paths, so it is pulled on demand rather than kept
   * live: the Refine dialog fetches it when opened, and the exclusion picker when its
   * section is expanded or explicitly rescanned.
   */
  const scanInputTags = async (): Promise<Record<string, number>> => {
    let counts: Record<string, number> = {};
    if (targetPaths.length > 0) {
      counts = { ...(await api.getTagCounts(targetPaths)) };
    }
    // Merge counts from text prompts
    splitLines(textInput).forEach(p => {
      splitPromptTags(p).forEach(tag => {
        counts[tag] = (counts[tag] || 0) + 1;
      });
    });
    return counts;
  };

  const rescanInputTags = async () => {
    const sig = inputSig;
    setScanningTags(true);
    try {
      setTagCounts(await scanInputTags());
      lastScannedSigRef.current = sig;
    } catch (e: any) {
      showToast(e.toString(), "error");
    } finally {
      setScanningTags(false);
    }
  };

  const openRefiner = async () => {
    const sig = inputSig;
    setLoading(true);
    try {
      setTagCounts(await scanInputTags());
      lastScannedSigRef.current = sig;
      setShowRefiner(true);
    } catch (e: any) {
      showToast(e.toString(), "error");
    } finally {
      setLoading(false);
    }
  };

  /** Pull the tag universe the first time the exclusion picker is revealed or when inputs changed. */
  const toggleFilters = () => {
    const next = !showFilters;
    setShowFilters(next);
    if (next && (Object.keys(tagCounts).length === 0 || lastScannedSigRef.current !== inputSig) && !scanningTags) {
      rescanInputTags();
    }
  };

  /**
   * Ask the backend what it makes of a set of tags. Returns an empty map when no
   * dictionary is installed, which is exactly what the rule UI wants: every count reads
   * zero and every toggle is inert, matching what a run would actually do.
   */
  const classifyTags = async (tags: string[]): Promise<Record<string, TagFacts>> => {
    if (tags.length === 0) return {};
    const facts = await api.tagDictClassify(tags);
    return Object.fromEntries(facts.map(f => [f.tag, f]));
  };

  const refreshTagFacts = async (tags: string[]) => {
    try {
      setTagFacts(await classifyTags(tags));
    } catch (e: any) {
      showToast(e.toString(), "error");
    }
  };

  /**
   * Install the dictionary without being asked, the first time the Workshop opens without
   * one. Silent on failure: offline is not an error the user asked to hear about, and the
   * section already says "not installed" and offers the button.
   */
  const autoInstallDictionary = async () => {
    if (dictAutoInstallTried) return;
    dictAutoInstallTried = true;
    setDownloadingDict(true);
    try {
      const status = await api.tagDictDownload();
      setDictStatus(status);
      showToast(`Tag dictionary installed — ${status.tagCount.toLocaleString()} tags`, "success");
    } catch {
      // Left to the manual Install button.
    } finally {
      setDownloadingDict(false);
    }
  };

  const downloadDictionary = async () => {
    setDownloadingDict(true);
    try {
      const status = await api.tagDictDownload();
      setDictStatus(status);
      await refreshTagFacts(inputTags);
      showToast(`Tag dictionary installed — ${status.tagCount.toLocaleString()} tags`, "success");
    } catch (e: any) {
      showToast(e.toString(), "error");
    } finally {
      setDownloadingDict(false);
    }
  };

  /**
   * Drop the exclusion-list entries the by-kind rules now cover.
   *
   * The hand-built lists grew mostly out of naming characters one at a time; once
   * "Character" is a rule, those lines are dead weight that only make the list harder to
   * read. An entry is pruned only when a currently-enabled rule would drop it anyway —
   * turning a rule back off therefore cannot resurrect a tag the pruned entry was the
   * only guard for, because the rule and the entry agreed on it.
   */
  const pruneCoveredEntries = async () => {
    setPruningLists(true);
    try {
      const entries = Array.from(new Set(filter.exact_match));
      const facts = await classifyTags(entries);
      if (Object.keys(facts).length === 0) {
        showToast("Install the tag dictionary first", "info");
        return;
      }
      const covered = (entry: string) => {
        const reason = tagExclusionReason(entry, { ...filter, exact_match: [], partial_match: [] }, facts[entry]);
        return reason === 'category' || reason === 'identity' || reason === 'rarity';
      };
      const exact = filter.exact_match.filter(e => !covered(e));
      const removed = filter.exact_match.length - exact.length;
      if (removed === 0) {
        showToast("Nothing to prune — no list entry is covered by an active rule", "info");
        return;
      }
      setFilter({ ...filter, exact_match: exact });
      showToast(`Pruned ${removed} entr${removed === 1 ? 'y' : 'ies'} the rules already cover`, "success");
    } catch (e: any) {
      showToast(e.toString(), "error");
    } finally {
      setPruningLists(false);
    }
  };

  /** Pull the tag universe and its dictionary facts the first time the rules are revealed or when inputs changed. */
  const toggleTagRules = () => {
    const next = !showTagRules;
    setShowTagRules(next);
    if (next && (Object.keys(tagCounts).length === 0 || lastScannedSigRef.current !== inputSig) && !scanningTags) {
      rescanInputTags();
    }
  };

  const saveFilterList = async (key: keyof FilterState, filename: string) => {
    try {
        const content = (filter[key] as string[]).join(', ');
        await api.writeFilterFile(filename, content);
        showToast(`Saved ${filename}`, 'success');
    } catch (e: any) {
        showToast(e.toString(), 'error');
    }
  };

  const copyToClipboard = () => {
    navigator.clipboard.writeText(orderedResults.join('\n'))
      .then(() => showToast(`Copied ${orderedResults.length} line(s) to clipboard`, "success"))
      .catch(e => showToast(`Copy failed: ${e}`, "error"));
  };

  const handleExport = async () => {
    if (orderedResults.length === 0) return;
    try {
      const path = await save({
        filters: [{ name: 'Text', extensions: ['txt'] }],
        defaultPath: 'wildcards.txt'
      });
      if (path) {
        await api.saveToFile(path, orderedResults.join('\n'));
        showToast("Exported successfully", "success");
      }
    } catch (e: any) {
      showToast(e.toString(), "error");
    }
  };

  const removePath = (path: string) => {
    const norm = normalizePath(path);
    setTargetPaths(targetPaths.filter(p => normalizePath(p) !== norm));
  };

  const clearPaths = () => setTargetPaths([]);

  const textLineCount = splitLines(textInput).length;
  const hasInput = targetPaths.length > 0 || textInput.trim() !== "";

  return (
    <>
    <ToolShell
      onClose={onClose}
      title="Wildcard Workshop"
      icon={<Wand2 className="w-3.5 h-3.5 text-blue-500" />}
      panelProps={{ "data-wildcard-modal": "" } as any}
      headerContent={
        <div role="tablist" aria-label="Workshop mode" className={SEGMENT}>
          <button
            role="tab"
            aria-selected={workshopMode === 'interactive'}
            onClick={() => setWorkshopMode('interactive')}
            className={`${SEGMENT_BTN} ${workshopMode === 'interactive' ? 'bg-solid-element text-white' : 'text-neutral-400 hover:text-white'}`}
          >
            Interactive
          </button>
          <button
            role="tab"
            aria-selected={workshopMode === 'batch'}
            onClick={() => setWorkshopMode('batch')}
            className={`${SEGMENT_BTN} ${workshopMode === 'batch' ? 'bg-solid-element text-white' : 'text-neutral-400 hover:text-white'}`}
          >
            Batch
          </button>
        </div>
      }
      headerActions={
        workshopMode === 'interactive' ? (
          <button
            onClick={() => setIsResultsOpen(!isResultsOpen)}
            className={`${ICON_BTN} hidden lg:flex ${isResultsOpen ? 'text-blue-400' : ''}`}
            title={isResultsOpen ? "Hide results" : "Show results"}
            aria-label={isResultsOpen ? "Hide results" : "Show results"}
            aria-pressed={isResultsOpen}
          >
            <PanelRight className="w-3.5 h-3.5" />
          </button>
        ) : undefined
      }
      status={
        workshopMode === 'batch' ? (
          <span className="truncate">Extract → clean → classify → save batch output</span>
        ) : (
          <>
            <span className="tabular-nums whitespace-nowrap">
              {targetPaths.length} images · {textLineCount} text lines · {results.length} results
            </span>
            <div className="flex-1" />
            {loading && <span className="text-blue-400 tabular-nums shrink-0">Processing {progress.toFixed(0)}%</span>}
          </>
        )
      }
    >
      {workshopMode === 'batch' ? (
        <WorkshopBatchPanel />
      ) : (
      <>
      {/* Desktop: three side-by-side rails. Below `lg` the same three regions stack into one
          scrolling column — the rails are never duplicated, only re-flowed. */}
      <div className="flex flex-1 min-h-0 overflow-hidden max-lg:flex-col max-lg:overflow-y-auto max-lg:scrollbar-thin">
        {/* Left Rail: input sources (tabbed) */}
        <aside className="w-full lg:w-[272px] shrink-0 flex flex-col min-h-0 max-lg:h-72 bg-solid-nested lg:border-r max-lg:border-b border-white/5">
          <InputRail
            activeTab={inputTab}
            counts={{ images: targetPaths.length, text: textLineCount }}
            onTabChange={setInputTab}
            actions={
              inputTab === 'images' ? (
                <>
                  <button onClick={handleImportFromViewer} className={`${BAR_BTN} bg-blue-600/10 hover:bg-blue-600/25 text-blue-400 border-blue-500/25`} title="Import the current viewer selection">
                    <LayoutGrid className="w-3 h-3" /> Viewer
                  </button>
                  <button onClick={handleAddFiles} className={ICON_BTN} title="Add image files" aria-label="Add image files"><FilePlus className="w-3.5 h-3.5" /></button>
                  <button onClick={handleAddFolder} className={ICON_BTN} title="Add a folder" aria-label="Add a folder"><FolderPlus className="w-3.5 h-3.5" /></button>
                  {targetPaths.length > 0 && (
                    <button onClick={clearPaths} className={ICON_BTN} title="Clear image list" aria-label="Clear image list"><Trash2 className="w-3.5 h-3.5" /></button>
                  )}
                </>
              ) : (
                <>
                  <button onClick={handleLoadTextFile} className={ICON_BTN} title="Load prompts from a .txt file" aria-label="Load prompts from file"><FileUp className="w-3.5 h-3.5" /></button>
                  {textInput !== "" && (
                    <button onClick={() => setTextInput("")} className={ICON_BTN} title="Clear text prompts" aria-label="Clear text prompts"><Trash2 className="w-3.5 h-3.5" /></button>
                  )}
                </>
              )
            }
          >
            {inputTab === 'images'
              ? <TargetImagesPanel paths={targetPaths} onRemove={removePath} />
              : <TextPromptsPanel value={textInput} onChange={setTextInput} />}
          </InputRail>
        </aside>

        {/* Center: run configuration */}
        <section className="flex-1 min-w-0 flex flex-col bg-solid-surface-elevated max-lg:shrink-0">
          <div className="flex-1 min-h-0 overflow-y-auto scrollbar-thin p-1.5 space-y-1.5 max-lg:overflow-visible">
            <CleaningBaseCard
              comparisonPath={comparisonPath}
              onClearComparisonPath={() => setComparisonPath(null)}
              onPickComparisonPath={pickComparisonPath}
              comparisonText={comparisonText}
              onComparisonTextChange={setComparisonText}
            />

            <WorkshopSettings
              threshold={threshold}
              onThresholdChange={setThreshold}
              filter={filter}
              onFilterChange={setFilter}
            />

            <TagRulesSection
              open={showTagRules}
              onToggle={toggleTagRules}
              filter={filter}
              onFilterChange={setFilter}
              uniqueTags={inputTags}
              facts={tagFacts}
              catalog={ruleCatalog}
              status={dictStatus}
              onDownload={downloadDictionary}
              downloading={downloadingDict}
              onPruneLists={pruneCoveredEntries}
              pruning={pruningLists}
              onRescan={rescanInputTags}
              scanning={scanningTags}
            />

            <ExclusionFiltersSection
              open={showFilters}
              onToggle={toggleFilters}
              filter={filter}
              onFilterChange={setFilter}
              onMergeTarget={setMergeTarget}
              onSaveFilterList={saveFilterList}
              uniqueTags={inputTags}
              facts={tagFacts}
              onRescan={rescanInputTags}
              scanning={scanningTags}
            />
          </div>

          {/* Action bar */}
          <div className="shrink-0 border-t border-white/5 bg-solid-panel p-1.5">
            {loading && (
              <div className="h-0.5 mb-1.5 bg-solid-base rounded-full overflow-hidden">
                <div className="h-full bg-blue-600 transition-all duration-300 ease-out" style={{ width: `${progress}%` }} />
              </div>
            )}
            <div className="flex items-center gap-1.5">
              <button
                onClick={runWorkshop}
                disabled={loading || !hasInput}
                className="flex-1 h-8 max-lg:h-12 flex items-center justify-center gap-1.5 bg-blue-600 hover:bg-blue-500 disabled:opacity-40 disabled:cursor-not-allowed rounded-md text-[10px] font-black uppercase tracking-wide text-white transition-colors active:scale-[0.99]"
              >
                {loading
                  ? <><RefreshCw className="w-3.5 h-3.5 animate-spin" /> Processing…</>
                  : <><Play className="w-3.5 h-3.5" /> Generate wildcards ({targetPaths.length} img + {textLineCount} text)</>}
              </button>
              <button
                onClick={openRefiner}
                disabled={!hasInput}
                className={`${BAR_BTN} ${BAR_BTN_GHOST} h-8 max-lg:h-12 disabled:opacity-40`}
                title="Refine exclusions from the tags present in the current input"
              >
                <ListFilter className="w-3.5 h-3.5" /> Refine
              </button>
            </div>
          </div>
        </section>

        {/* Right Rail: results */}
        <aside className={`shrink-0 min-h-0 flex-col bg-solid-nested overflow-hidden flex w-full max-lg:h-96 max-lg:border-t border-white/5 ${isResultsOpen ? 'lg:flex lg:w-[320px] lg:border-l' : 'lg:hidden'}`}>
          <WorkshopResults
            results={orderedResults}
            order={filter.result_order}
            orderSeed={filter.order_seed}
            onOrderChange={result_order => setFilter({ ...filter, result_order })}
            onReroll={() => setFilter({ ...filter, order_seed: (filter.order_seed + 1) >>> 0 })}
            onCopy={copyToClipboard}
            onExport={handleExport}
          />
        </aside>
      </div>
      </>
      )}
    </ToolShell>

      {showRefiner && (
        <TagRefiner
            tagCounts={tagCounts}
            filter={filter}
            facts={tagFacts}
            onClose={() => setShowRefiner(false)}
            onApply={async (excluded) => {
                const newFilter = {...filter, exact_match: excluded};
                setFilter(newFilter);
                setShowRefiner(false);

                // Auto-save exact match filter
                try {
                    const content = excluded.join(', ');
                    await api.writeFilterFile('default_exact_exclusion.txt', content);
                    showToast(`Applied & Saved ${excluded.length} exclusions`, 'success');
                } catch (e: any) {
                    showToast(`Applied but failed to save: ${e}`, 'error');
                }
            }}
        />
      )}

      {mergeTarget && (
        <MergeFilterModal
            onMerge={handleMerge}
            onClose={() => setMergeTarget(null)}
        />
      )}
    </>
  );
};
