import { useState, useEffect, useRef } from "react";
import { api, assetSrc } from "../api";

export const GRID_THUMB_SIZE = 512;
/** The preview under the single viewer's full image, and in the Compare panes. */
export const PREVIEW_THUMB_SIZE = 1024;

/**
 * How soon a thumbnail is needed, highest first.
 *
 * - `main`: what the viewer shows right now — the preview under the full image, the Compare panes,
 *   the batch view's tiles. Always first in line.
 * - `visible`: a tile on screen in the library grid. In line after `main`.
 * - `prefetch`: a guess at what comes next. Held back for a moment after every image change, and
 *   dropped then unless something still waits on it.
 */
export type ThumbPriority = 'main' | 'visible' | 'prefetch';
const RANK: Record<ThumbPriority, number> = { prefetch: 0, visible: 1, main: 2 };

/** A request dropped before it ran. Not a failure: nothing is wrong with the image. */
export class ThumbnailCancelled extends Error {
  constructor() {
    super("Thumbnail request cancelled");
    this.name = "ThumbnailCancelled";
  }
}

interface Task {
  key: string;
  path: string;
  size: number;
  rank: number;
  /** Views on screen waiting for the result (see `acquireThumbnail`). */
  holders: number;
  /** Also asked for by a fire-and-forget request, which never lets go of it. */
  speculative: boolean;
  /** Still waiting in `queue`; false once it has started. */
  queued: boolean;
  promise: Promise<string>;
  resolve: (file: string) => void;
  reject: (reason: unknown) => void;
}

// Waiting tasks in rank order, first come first served within a rank.
const queue: Task[] = [];
// Every task not yet settled, waiting or running, by path and size: a second request for the same
// thumbnail joins the first. Size is part of the key, so the 1024px preview and the 512px tile of
// one image are separate requests that never cancel each other.
const tasks = new Map<string, Task>();
let running = 0;
let runningBackground = 0;
const MAX_RUNNING = 12;
// Below `main`, at most this many run at once. The backend decodes 4 originals at a time and the
// rest wait their turn inside it, where a main request arriving later would queue behind every one
// of them; keeping the background short is what lets the image on screen go first.
const MAX_BACKGROUND = 6;

const enqueue = (task: Task) => {
  task.queued = true;
  let at = queue.length;
  while (at > 0 && queue[at - 1].rank < task.rank) at--;
  queue.splice(at, 0, task);
};

const unqueue = (task: Task) => {
  const at = queue.indexOf(task);
  if (at !== -1) queue.splice(at, 1);
  task.queued = false;
};

/** Give a task another rank, moving it to that rank's place in line if it is still waiting. */
const rerank = (task: Task, rank: number) => {
  task.rank = rank;
  if (!task.queued) return;
  unqueue(task);
  enqueue(task);
};

/** Take a waiting task out of line for good; anyone still holding its promise learns why. */
const drop = (task: Task) => {
  unqueue(task);
  if (tasks.get(task.key) === task) tasks.delete(task.key);
  task.reject(new ThumbnailCancelled());
};

// For a moment after the main image changes, speculative work waits, so the request for the image
// the user just landed on is not stuck behind guesses about the next ones.
let mainLocked = false;
let unlockTimer: ReturnType<typeof setTimeout> | undefined;

const pump = () => {
  while (running < MAX_RUNNING && queue.length > 0) {
    // The queue is in rank order: when the front can't start, nothing behind it can either.
    const next = queue[0];
    if (next.rank < RANK.main) {
      if (runningBackground >= MAX_BACKGROUND) return;
      if (mainLocked && next.rank === RANK.prefetch) return;
    }
    queue.shift();
    next.queued = false;
    const background = next.rank < RANK.main;
    running++;
    if (background) runningBackground++;
    api.getThumbnail(next.path, next.size).then(next.resolve, next.reject).finally(() => {
      running--;
      if (background) runningBackground--;
      if (tasks.get(next.key) === next) tasks.delete(next.key);
      pump();
    });
  }
};

/**
 * The main image changed. Speculative requests nothing waits on are dropped — they were guesses
 * around the image just left — and the remaining speculative work is held back for `holdMs`, so
 * the new image goes first. A call during the hold restarts it rather than ending it early.
 */
export const notifyMainImageChange = (holdMs = 400) => {
  for (const task of [...queue]) {
    if (task.rank === RANK.prefetch && task.holders === 0) drop(task);
  }
  mainLocked = true;
  clearTimeout(unlockTimer);
  unlockTimer = setTimeout(() => {
    mainLocked = false;
    pump();
  }, holdMs);
};

const taskFor = (path: string, size: number, rank: number): Task => {
  const key = `${path}|${size}`;
  const existing = tasks.get(key);
  if (existing) {
    if (rank > existing.rank) rerank(existing, rank);
    return existing;
  }
  let resolve!: (file: string) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<string>((res, rej) => { resolve = res; reject = rej; });
  // A dropped prefetch that nobody listened to is not an unhandled error.
  promise.catch(() => {});
  const task: Task = { key, path, size, rank, holders: 0, speculative: false, queued: false, promise, resolve, reject };
  tasks.set(key, task);
  enqueue(task);
  pump();
  return task;
};

/**
 * Ask for `path`'s thumbnail at `size` without waiting around for it: the request stays in line
 * until it runs or, at `prefetch` priority, until an image change drops it. Resolves to the cached
 * file's path.
 */
export const scheduleThumbnailGeneration = (
  path: string, priority: ThumbPriority = 'visible', size = GRID_THUMB_SIZE
): Promise<string> => {
  const task = taskFor(path, size, RANK[priority]);
  task.speculative = true;
  return task.promise;
};

/**
 * Ask for a thumbnail on behalf of something on screen, and `release` once it no longer needs it.
 * A request nothing else waits on is then dropped before it runs; views still waiting on the same
 * thumbnail keep theirs, because letting go only ever affects the one that let go.
 */
export const acquireThumbnail = (
  path: string, size: number, priority: ThumbPriority
): { promise: Promise<string>; release: () => void } => {
  const task = taskFor(path, size, RANK[priority]);
  task.holders++;
  let released = false;
  return {
    promise: task.promise,
    release: () => {
      if (released) return;
      released = true;
      task.holders--;
      if (task.holders > 0 || !task.queued) return;
      // A prefetch asked for it too: let it run as one.
      if (task.speculative) rerank(task, RANK.prefetch);
      else drop(task);
    },
  };
};

// Resolved thumbnail-URL cache keyed by path+mtime+reloadTimestamp. A folder update that
// inserts/removes files reflows the virtualized grid, remounting Thumbnails that cross row
// boundaries; without this cache each remount would reset to the spinner and refetch (making
// the whole grid appear to refresh). Unchanged files (same path+mtime) render instantly from here.
const thumbUrlCache = new Map<string, string>();
const THUMB_CACHE_MAX = 4000;
const thumbCacheKey = (path: string, size: number, mtime?: number, reloadTimestamp?: number) =>
  `${path}|${size}|${mtime ?? ''}|${reloadTimestamp ?? ''}`;
const setThumbCache = (key: string, url: string) => {
  thumbUrlCache.set(key, url);
  if (thumbUrlCache.size > THUMB_CACHE_MAX) {
    const evict = Math.ceil(THUMB_CACHE_MAX * 0.1);
    let i = 0;
    for (const k of thumbUrlCache.keys()) { thumbUrlCache.delete(k); if (++i >= evict) break; }
  }
};

/**
 * A thumbnail URL already resolved this session, if there is one.
 *
 * Lets a viewer paint from whatever size is on hand — the grid has usually rendered the 512px
 * version of everything on screen — instead of waiting on a larger one that has to be
 * generated first (a decode, resize and re-encode per image).
 */
export const cachedThumbUrl = (
  path: string, size: number, mtime?: number, reloadTimestamp?: number
): string | null => thumbUrlCache.get(thumbCacheKey(path, size, mtime, reloadTimestamp)) ?? null;

/**
 * Resolve a thumbnail URL for a view on screen and remember it, so a later view of the same image
 * is instant. `release` when the view goes away or moves on, as with `acquireThumbnail`.
 */
export const requestThumbUrl = (
  path: string, size: number, priority: ThumbPriority, mtime?: number, reloadTimestamp?: number
): { url: Promise<string>; release: () => void } => {
  const key = thumbCacheKey(path, size, mtime, reloadTimestamp);
  const hit = thumbUrlCache.get(key);
  if (hit) return { url: Promise.resolve(hit), release: () => {} };
  const request = acquireThumbnail(path, size, priority);
  const url = request.promise.then(file => {
    const resolved = assetSrc(file, reloadTimestamp);
    setThumbCache(key, resolved);
    return resolved;
  });
  return { url, release: request.release };
};

interface ThumbnailProps {
  path: string;
  mtime?: number;
  reloadTimestamp?: number;
  className?: string;
  onClick?: () => void;
  onContextMenu?: (e: React.MouseEvent) => void;
  fit?: "cover" | "contain";
  delay?: number;
  /** Floor on the box's height while loading; 0 where the caller sizes the box exactly. */
  minHeight?: number;
  /** How soon it is needed. A hidden tile that only warms the cache passes `prefetch`. */
  priority?: ThumbPriority;
}

export const Thumbnail = ({ path, mtime, reloadTimestamp, className, onClick, onContextMenu, fit = "cover", delay = 100, minHeight = 100, priority = 'visible' }: ThumbnailProps) => {
  const initialCached = thumbUrlCache.get(thumbCacheKey(path, GRID_THUMB_SIZE, mtime, reloadTimestamp)) ?? null;
  const [src, setSrc] = useState<string | null>(initialCached);
  const [loading, setLoading] = useState(!initialCached);
  const [loadedPath, setLoadedPath] = useState<string | null>(initialCached ? path : null);
  const pathRef = useRef(path);
  // A warm-up tile is never seen, so it has no use for the full image as a stand-in.
  const showsOriginalOnFailure = priority !== 'prefetch';

  useEffect(() => {
    const key = thumbCacheKey(path, GRID_THUMB_SIZE, mtime, reloadTimestamp);
    pathRef.current = path;

    // Already resolved (e.g. re-mounted by list reflow) — render instantly, no refetch.
    const hit = thumbUrlCache.get(key);
    if (hit) {
      setSrc(hit);
      setLoadedPath(path);
      setLoading(false);
      return;
    }

    setLoading(true);
    let active = true;
    let release = () => {};

    const fetchThumb = () => {
      const request = acquireThumbnail(path, GRID_THUMB_SIZE, priority);
      release = request.release;
      request.promise
        .then(res => {
          if (active && pathRef.current === path) {
            const url = assetSrc(res, reloadTimestamp);
            setThumbCache(key, url);
            setSrc(url);
            setLoadedPath(path);
            setLoading(false);
          }
        })
        .catch((err) => {
          // Dropped, not failed. Treating it as a failure used to load the original — tens of MB
          // for an upscale — into the tile whenever another view of the same image unmounted.
          if (err instanceof ThumbnailCancelled) return;
          console.error("Thumbnail failed", path, err);
          if (active && pathRef.current === path) {
            if (showsOriginalOnFailure) {
              setSrc(assetSrc(path, reloadTimestamp));
              setLoadedPath(path);
            }
            setLoading(false);
          }
        });
    };

    let timer: ReturnType<typeof setTimeout> | undefined;
    if (delay > 0) {
      timer = setTimeout(fetchThumb, delay);
    } else {
      fetchThumb();
    }

    return () => {
      active = false;
      if (timer) clearTimeout(timer);
      release();
    };
  }, [path, mtime, reloadTimestamp, delay, priority]);

  const isCorrectPath = loadedPath === path;

  return (
    <div
      className={`overflow-hidden bg-solid-panel flex items-center justify-center relative ${className || ""}`}
      onClick={onClick}
      onContextMenu={onContextMenu}
      style={{ minHeight: `${minHeight}px` }}
    >
      {src && (
        <img
          src={src}
          key={src}
          decoding="async"
          draggable={false}
          className={`w-full h-full ${fit === "cover" ? 'object-cover' : 'object-contain'} transition-all duration-300 ${!isCorrectPath || loading ? 'opacity-40 scale-95 blur-sm' : 'opacity-100 scale-100 blur-0'} animate-in fade-in`}
          onError={() => {
             thumbUrlCache.delete(thumbCacheKey(path, GRID_THUMB_SIZE, mtime, reloadTimestamp));
             if (!showsOriginalOnFailure) {
                setLoading(false);
                return;
             }
             const fallback = assetSrc(path, reloadTimestamp);
             if (src !== fallback) {
                setSrc(fallback);
                setLoadedPath(path);
                setLoading(false);
             } else {
                setLoading(false);
             }
          }}
        />
      )}
      {loading && (
        <div className="absolute inset-0 flex items-center justify-center z-10">
          <div className="w-5 h-5 border-2 border-white/10 border-t-blue-500 rounded-full animate-spin" />
        </div>
      )}
    </div>
  );
};
