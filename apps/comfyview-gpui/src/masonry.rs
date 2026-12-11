//! PoC Item 3: 10,000+ Virtualized Masonry `Element` + bounded `RenderImage` GPU texture LRU.

use crate::PocItemStatus;
use comfy_core::thumbnails::{RgbaThumbnail, ThumbCancelToken};
use fast_image_resize::{
    images::{Image as FirImage, ImageRef as FirImageRef},
    FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer,
};
use gpui_kit::{point, px, App, RenderImage, ScrollHandle, SharedString, Window};
use image::{
    codecs::{jpeg::JpegEncoder, png::PngEncoder},
    ExtendedColorType, Frame, ImageEncoder, RgbaImage,
};
use serde::{Deserialize, Serialize};
use smallvec::smallvec;
use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub use crate::elements::masonry_grid::{MasonryGrid, MasonryPrepaintState, TileQuickAction};
pub use crate::elements::rgba_buffer_to_render_image;

#[cfg(target_os = "windows")]
use windows::Win32::System::{
    ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX},
    Threading::GetCurrentProcess,
};

/// Gap between masonry tiles and outer gutter in logical pixels (matches `ImageGrid.tsx`).
pub const GAP: f32 = 6.0;
/// Overscan rows above the viewport (multiplied by `col_width`).
pub const OVERSCAN_ROWS_ABOVE: f32 = 0.5;
/// Overscan rows below the viewport (multiplied by `col_width`).
pub const OVERSCAN_ROWS_BELOW: f32 = 1.5;
/// Fallback height/width ratio when an image has unknown or zero dimensions.
pub const FALLBACK_RATIO: f32 = 1.0;
/// Shortest-column hysteresis in pixels to avoid column jitter on nearly equal columns.
pub const COLUMN_HYSTERESIS_PX: f32 = 0.5;

/// Default bounded GPU texture LRU entry capacity.
pub const DEFAULT_MAX_CACHE_ENTRIES: usize = 512;
/// Default bounded GPU texture LRU byte capacity (256 MiB).
pub const DEFAULT_MAX_CACHE_BYTES: usize = 256 * 1024 * 1024;
/// Default target thumbnail edge length in pixels.
pub const DEFAULT_TARGET_SIZE: u32 = 256;

/// Deterministic non-zero 64-bit FNV-1a ID from normalized lowercase image path.
pub fn stable_image_id(path: &str) -> u64 {
    let norm = comfy_core::paths::normalize_path(path).to_lowercase();
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in norm.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    if h == 0 {
        1
    } else {
        h
    }
}

/// Metadata for a single tile in the virtualized masonry grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MasonryItem {
    pub id: u64,
    pub path: String,
    pub name: String,
    pub mtime: u64,
    pub size: u64,
    pub width: u32,
    pub height: u32,
    pub batch_key: u64,
    pub checked: bool,
    pub error: bool,
    pub error_reason: Option<String>,
    pub retry_count: u8,
    pub color_hint: u32,
}

impl MasonryItem {
    pub fn new(
        id: u64,
        path: impl Into<String>,
        name: impl Into<String>,
        mtime: u64,
        width: u32,
        height: u32,
    ) -> Self {
        Self {
            id,
            path: path.into(),
            name: name.into(),
            mtime,
            size: 0,
            width,
            height,
            batch_key: 0,
            checked: false,
            error: false,
            error_reason: None,
            retry_count: 0,
            color_hint: 0x3b82f6,
        }
    }

    pub fn from_poc(id: u64, mtime: u64, width: u32, height: u32, color_hint: u32) -> Self {
        Self {
            id,
            path: format!("poc/{id}.png"),
            name: format!("{id}.png"),
            mtime,
            size: 0,
            width,
            height,
            batch_key: 0,
            checked: false,
            error: false,
            error_reason: None,
            retry_count: 0,
            color_hint,
        }
    }

    #[inline]
    pub fn dims(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Height-over-width aspect ratio, falling back to `FALLBACK_RATIO` if dimensions are invalid.
    #[inline]
    pub fn aspect_ratio(&self) -> f32 {
        if self.width > 0 && self.height > 0 {
            self.height as f32 / self.width as f32
        } else {
            FALLBACK_RATIO
        }
    }

    /// Key for looking up this item's GPU texture at `target_size`.
    #[inline]
    pub fn texture_key(&self, target_size: u32) -> TextureKey {
        TextureKey {
            id: self.id,
            mtime: self.mtime,
            size: self.size,
            target_size,
        }
    }
}

/// Flat-array masonry layout with per-column strictly increasing `y` indices for O(cols * log(N/cols)) queries.
#[derive(Debug, Clone, Default)]
pub struct MasonryLayout {
    pub x: Vec<f32>,
    pub y: Vec<f32>,
    pub h: Vec<f32>,
    pub columns: Vec<Vec<usize>>,
    pub total_height: f32,
    pub col_width: f32,
    pub col_count: usize,
    pub gap: f32,
    pub container_width: f32,
}

impl MasonryLayout {
    /// Compute shortest-column masonry layout matching `ImageGrid.tsx` (`0.5px` hysteresis).
    pub fn compute(aspects: &[f32], width: f32, cols: usize, gap: f32) -> Self {
        let cols = cols.max(1);
        let gap = gap.max(0.0);
        let col_width = ((width - gap * (cols as f32 + 1.0)) / cols as f32).max(1.0);
        let mut col_y = vec![gap; cols];
        let mut columns = vec![Vec::new(); cols];
        let n = aspects.len();
        let mut x = Vec::with_capacity(n);
        let mut y = Vec::with_capacity(n);
        let mut h = Vec::with_capacity(n);

        for (i, &raw_ratio) in aspects.iter().enumerate() {
            let ratio = if raw_ratio.is_finite() && raw_ratio > 0.0 {
                raw_ratio
            } else {
                FALLBACK_RATIO
            };
            let mut k = 0usize;
            for c in 1..cols {
                if col_y[c] < col_y[k] - COLUMN_HYSTERESIS_PX {
                    k = c;
                }
            }
            let height = col_width * ratio;
            x.push(gap + k as f32 * (col_width + gap));
            y.push(col_y[k]);
            h.push(height);
            col_y[k] += height + gap;
            columns[k].push(i);
        }

        let total_height = col_y.iter().copied().fold(gap, f32::max);
        Self {
            x,
            y,
            h,
            columns,
            total_height,
            col_width,
            col_count: cols,
            gap,
            container_width: width,
        }
    }

    /// Convenience helper computing layout directly from `&[MasonryItem]`.
    pub fn compute_for_items(items: &[MasonryItem], width: f32, cols: usize, gap: f32) -> Self {
        let aspects: Vec<f32> = items.iter().map(MasonryItem::aspect_ratio).collect();
        Self::compute(&aspects, width, cols, gap)
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.x.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.x.is_empty()
    }

    /// Indices whose tile box overlaps `[top, bottom]`, sorted ascending (`O(cols * log(N/cols))`).
    pub fn visible_indices(&self, top: f32, bottom: f32) -> Vec<usize> {
        if self.x.is_empty() || bottom < top {
            return Vec::new();
        }
        let mut out = Vec::new();
        for col in &self.columns {
            let lo = col.partition_point(|&i| self.y[i] + self.h[i] < top);
            for &i in &col[lo..] {
                if self.y[i] > bottom {
                    break;
                }
                out.push(i);
            }
        }
        out.sort_unstable();
        out
    }

    /// Visible indices expanded by `OVERSCAN_ROWS_ABOVE` and `OVERSCAN_ROWS_BELOW` times `col_width`.
    pub fn visible_indices_with_overscan(
        &self,
        scroll_top: f32,
        viewport_height: f32,
    ) -> Vec<usize> {
        let top = scroll_top - OVERSCAN_ROWS_ABOVE * self.col_width;
        let bottom = scroll_top + viewport_height + OVERSCAN_ROWS_BELOW * self.col_width;
        self.visible_indices(top, bottom)
    }

    /// First item whose box extends below `top`, choosing the one with smallest `y`.
    pub fn anchor_at(&self, top: f32) -> Option<usize> {
        let mut best: Option<usize> = None;
        for col in &self.columns {
            let lo = col.partition_point(|&i| self.y[i] + self.h[i] <= top);
            if let Some(&i) = col.get(lo) {
                best = match best {
                    None => Some(i),
                    Some(prev) => {
                        if self.y[i] < self.y[prev] || (self.y[i] == self.y[prev] && i < prev) {
                            Some(i)
                        } else {
                            Some(prev)
                        }
                    }
                };
            }
        }
        best
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct StickyAnchor {
    anchor_id: u64,
    /// `scroll_top - tile_y`: pixel offset of viewport top relative to the anchor tile's top.
    offset_within_tile: f32,
    last_reconciled_scroll: f32,
}

/// Epoch-aware scroll anchor manager fixing `ImageGrid.tsx`'s stale-scroll bug on folder/filter changes.
#[derive(Debug, Clone)]
pub struct ScrollAnchorManager {
    folder_epoch: u64,
    prev_layout: Option<MasonryLayout>,
    prev_item_ids: Vec<u64>,
    sticky_anchor: Option<StickyAnchor>,
}

impl Default for ScrollAnchorManager {
    fn default() -> Self {
        Self::new(0)
    }
}

impl ScrollAnchorManager {
    pub fn new(folder_epoch: u64) -> Self {
        Self {
            folder_epoch,
            prev_layout: None,
            prev_item_ids: Vec::new(),
            sticky_anchor: None,
        }
    }

    pub fn folder_epoch(&self) -> u64 {
        self.folder_epoch
    }

    /// Record the anchor tile at `scroll_top` so subsequent relayouts preserve this offset.
    pub fn record_anchor_at(&mut self, layout: &MasonryLayout, item_ids: &[u64], scroll_top: f32) {
        self.sticky_anchor = layout.anchor_at(scroll_top).and_then(|idx| {
            item_ids.get(idx).copied().map(|id| StickyAnchor {
                anchor_id: id,
                offset_within_tile: scroll_top - layout.y[idx],
                last_reconciled_scroll: scroll_top,
            })
        });
    }

    fn sample_and_reconcile(
        prev_layout: &MasonryLayout,
        prev_item_ids: &[u64],
        new_layout: &MasonryLayout,
        new_item_ids: &[u64],
        current_scroll_top: f32,
        max_scroll: f32,
        out_sticky: &mut Option<StickyAnchor>,
    ) -> f32 {
        if let Some(anchor_prev) = prev_layout.anchor_at(current_scroll_top) {
            let anchor_id = prev_item_ids.get(anchor_prev).copied();
            let new_anchor = anchor_id.and_then(|id| {
                if prev_item_ids.get(anchor_prev).copied() == Some(id)
                    && new_item_ids.get(anchor_prev).copied() == Some(id)
                {
                    Some((id, anchor_prev))
                } else {
                    new_item_ids
                        .iter()
                        .position(|&cand| cand == id)
                        .map(|b| (id, b))
                }
            });
            if let Some((id, b)) = new_anchor {
                let offset_within_tile = current_scroll_top - prev_layout.y[anchor_prev];
                let preserved = (new_layout.y[b] + offset_within_tile).clamp(0.0, max_scroll);
                *out_sticky = Some(StickyAnchor {
                    anchor_id: id,
                    offset_within_tile,
                    last_reconciled_scroll: preserved,
                });
                preserved
            } else {
                current_scroll_top.clamp(0.0, max_scroll)
            }
        } else {
            current_scroll_top.clamp(0.0, max_scroll)
        }
    }

    /// Reconcile scroll offset across epoch transitions (reset to top or follow target) and
    /// same-epoch relayouts (resize / async dimension arrival preserving top anchor's pixel offset).
    pub fn reconcile_scroll(
        &mut self,
        folder_epoch: u64,
        new_layout: &MasonryLayout,
        new_item_ids: &[u64],
        current_scroll_top: f32,
        viewport_height: f32,
        follow_index: Option<usize>,
    ) -> f32 {
        let max_scroll = (new_layout.total_height - viewport_height).max(0.0);
        let mut next_sticky: Option<StickyAnchor> = None;

        let target_scroll = if folder_epoch != self.folder_epoch {
            self.folder_epoch = folder_epoch;
            if let Some(idx) = follow_index.filter(|&i| i < new_layout.len()) {
                let center = new_layout.y[idx] + new_layout.h[idx] * 0.5 - viewport_height * 0.5;
                center.clamp(0.0, max_scroll)
            } else {
                // Always reset to top on folder/filter epoch change, even when unlocked (Triage/Peaking).
                0.0
            }
        } else if new_layout.is_empty() {
            0.0
        } else if let Some(idx) = follow_index.filter(|&i| i < new_layout.len()) {
            let center = new_layout.y[idx] + new_layout.h[idx] * 0.5 - viewport_height * 0.5;
            center.clamp(0.0, max_scroll)
        } else if let Some(sticky) = self
            .sticky_anchor
            .filter(|s| (current_scroll_top - s.last_reconciled_scroll).abs() <= 0.5)
        {
            if let Some(b) = new_item_ids
                .iter()
                .position(|&cand| cand == sticky.anchor_id)
            {
                let preserved =
                    (new_layout.y[b] + sticky.offset_within_tile).clamp(0.0, max_scroll);
                next_sticky = Some(StickyAnchor {
                    anchor_id: sticky.anchor_id,
                    offset_within_tile: sticky.offset_within_tile,
                    last_reconciled_scroll: preserved,
                });
                preserved
            } else if let Some(prev_layout) = &self.prev_layout {
                Self::sample_and_reconcile(
                    prev_layout,
                    &self.prev_item_ids,
                    new_layout,
                    new_item_ids,
                    current_scroll_top,
                    max_scroll,
                    &mut next_sticky,
                )
            } else {
                current_scroll_top.clamp(0.0, max_scroll)
            }
        } else if let Some(prev_layout) = &self.prev_layout {
            Self::sample_and_reconcile(
                prev_layout,
                &self.prev_item_ids,
                new_layout,
                new_item_ids,
                current_scroll_top,
                max_scroll,
                &mut next_sticky,
            )
        } else {
            current_scroll_top.clamp(0.0, max_scroll)
        };

        self.sticky_anchor = next_sticky;
        self.prev_layout = Some(new_layout.clone());
        self.prev_item_ids = new_item_ids.to_vec();
        target_scroll
    }
}

/// Compute nearest-edge scroll top to reveal `idx` without recentering already-visible tiles.
pub fn compute_nearest_edge_reveal(
    layout: &MasonryLayout,
    idx: usize,
    current_scroll_top: f32,
    viewport_height: f32,
    edge_margin: f32,
) -> f32 {
    if idx >= layout.len() || viewport_height <= 0.0 {
        return current_scroll_top.max(0.0);
    }
    let max_scroll = (layout.total_height - viewport_height).max(0.0);
    let cur = current_scroll_top.clamp(0.0, max_scroll);
    let tile_top = layout.y[idx];
    let tile_h = layout.h[idx];
    let tile_bottom = tile_top + tile_h;
    let view_top = cur;
    let view_bottom = cur + viewport_height;

    if tile_top >= view_top && tile_bottom <= view_bottom {
        cur
    } else if tile_top < view_top || tile_h >= viewport_height {
        (tile_top - edge_margin).clamp(0.0, max_scroll)
    } else {
        (tile_bottom + edge_margin - viewport_height).clamp(0.0, max_scroll)
    }
}

/// Cache key identifying a decoded thumbnail texture by `(id, mtime, size, target_size)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TextureKey {
    pub id: u64,
    pub mtime: u64,
    pub size: u64,
    pub target_size: u32,
}

/// Compute exact RGBA/BGRA byte size (`width * height * 4` across frames) of a `RenderImage`.
pub fn render_image_byte_size(image: &RenderImage) -> usize {
    let mut total = 0usize;
    for frame_idx in 0..image.frame_count() {
        let size = image.size(frame_idx);
        let w = size.width.0.max(0) as usize;
        let h = size.height.0.max(0) as usize;
        total = total.saturating_add(w.saturating_mul(h).saturating_mul(4));
    }
    total
}

struct LruNode {
    key: TextureKey,
    image: Arc<RenderImage>,
    byte_size: usize,
    prev: Option<usize>,
    next: Option<usize>,
}

/// Bounded O(1) GPU texture LRU enforcing both `max_entries` and `max_bytes`.
///
/// Evictions return `Arc<RenderImage>` so callers can invoke `cx.drop_image(evicted, Some(window))`
/// to release `DirectXAtlas` `ID3D11Texture2D` tiles/VRAM.
pub struct TextureLruCache {
    max_entries: usize,
    max_bytes: usize,
    current_bytes: usize,
    slots: Vec<Option<LruNode>>,
    free_slots: Vec<usize>,
    map: HashMap<TextureKey, usize>,
    head: Option<usize>, // Most recently used
    tail: Option<usize>, // Least recently used
    eviction_count: u64,
    hit_count: u64,
    miss_count: u64,
}

impl Default for TextureLruCache {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_CACHE_ENTRIES, DEFAULT_MAX_CACHE_BYTES)
    }
}

impl TextureLruCache {
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            max_entries,
            max_bytes,
            current_bytes: 0,
            slots: Vec::new(),
            free_slots: Vec::new(),
            map: HashMap::new(),
            head: None,
            tail: None,
            eviction_count: 0,
            hit_count: 0,
            miss_count: 0,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    #[inline]
    pub fn current_bytes(&self) -> usize {
        self.current_bytes
    }

    #[inline]
    pub fn max_entries(&self) -> usize {
        self.max_entries
    }

    #[inline]
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    #[inline]
    pub fn eviction_count(&self) -> u64 {
        self.eviction_count
    }

    #[inline]
    pub fn hit_count(&self) -> u64 {
        self.hit_count
    }

    #[inline]
    pub fn miss_count(&self) -> u64 {
        self.miss_count
    }

    #[inline]
    pub fn contains(&self, key: &TextureKey) -> bool {
        self.map.contains_key(key)
    }

    /// Read-only lookup without changing LRU recency or hit/miss counters.
    pub fn peek(&self, key: &TextureKey) -> Option<&Arc<RenderImage>> {
        let &slot_idx = self.map.get(key)?;
        self.slots[slot_idx].as_ref().map(|n| &n.image)
    }

    /// Look up a texture and promote it to MRU on hit.
    pub fn get(&mut self, key: &TextureKey) -> Option<Arc<RenderImage>> {
        if let Some(&slot_idx) = self.map.get(key) {
            self.hit_count += 1;
            self.move_to_front(slot_idx);
            self.slots[slot_idx].as_ref().map(|n| Arc::clone(&n.image))
        } else {
            self.miss_count += 1;
            None
        }
    }

    /// Insert or replace a `RenderImage` and return all evicted `RenderImage`s for `cx.drop_image`.
    pub fn insert(
        &mut self,
        key: TextureKey,
        image: Arc<RenderImage>,
        byte_size: Option<usize>,
    ) -> Vec<Arc<RenderImage>> {
        let byte_size = byte_size.unwrap_or_else(|| render_image_byte_size(&image));
        let mut evicted = Vec::new();

        if let Some(old_img) = self.remove(&key) {
            if !Arc::ptr_eq(&old_img, &image) {
                evicted.push(old_img);
            }
        }

        if self.max_entries == 0 || byte_size > self.max_bytes {
            self.eviction_count += 1;
            evicted.push(image);
            return evicted;
        }

        let slot_idx = self.alloc_slot(LruNode {
            key,
            image,
            byte_size,
            prev: None,
            next: self.head,
        });
        if let Some(old_head) = self.head {
            if let Some(node) = self.slots[old_head].as_mut() {
                node.prev = Some(slot_idx);
            }
        }
        self.head = Some(slot_idx);
        if self.tail.is_none() {
            self.tail = Some(slot_idx);
        }
        self.map.insert(key, slot_idx);
        self.current_bytes = self.current_bytes.saturating_add(byte_size);

        while self.map.len() > self.max_entries || self.current_bytes > self.max_bytes {
            let Some(tail_idx) = self.tail else {
                break;
            };
            if let Some(node) = self.unlink_slot(tail_idx) {
                self.map.remove(&node.key);
                self.current_bytes = self.current_bytes.saturating_sub(node.byte_size);
                self.eviction_count += 1;
                evicted.push(node.image);
            }
        }

        evicted
    }

    /// Remove a specific key without incrementing `eviction_count`.
    pub fn remove(&mut self, key: &TextureKey) -> Option<Arc<RenderImage>> {
        let slot_idx = self.map.remove(key)?;
        let node = self.unlink_slot(slot_idx)?;
        self.current_bytes = self.current_bytes.saturating_sub(node.byte_size);
        Some(node.image)
    }

    /// Clear all cached textures and return them for `cx.drop_image`.
    pub fn clear(&mut self) -> Vec<Arc<RenderImage>> {
        let mut dropped = Vec::with_capacity(self.map.len());
        while let Some(tail_idx) = self.tail {
            if let Some(node) = self.unlink_slot(tail_idx) {
                self.map.remove(&node.key);
                self.current_bytes = self.current_bytes.saturating_sub(node.byte_size);
                dropped.push(node.image);
            }
        }
        self.map.clear();
        self.current_bytes = 0;
        dropped
    }

    fn alloc_slot(&mut self, node: LruNode) -> usize {
        if let Some(idx) = self.free_slots.pop() {
            self.slots[idx] = Some(node);
            idx
        } else {
            let idx = self.slots.len();
            self.slots.push(Some(node));
            idx
        }
    }

    fn move_to_front(&mut self, slot_idx: usize) {
        if self.head == Some(slot_idx) {
            return;
        }
        let (prev, next) = match self.slots[slot_idx].as_ref() {
            Some(node) => (node.prev, node.next),
            None => return,
        };
        if let Some(p) = prev {
            if let Some(p_node) = self.slots[p].as_mut() {
                p_node.next = next;
            }
        }
        if let Some(n) = next {
            if let Some(n_node) = self.slots[n].as_mut() {
                n_node.prev = prev;
            }
        }
        if self.tail == Some(slot_idx) {
            self.tail = prev;
        }
        if let Some(old_head) = self.head {
            if let Some(h_node) = self.slots[old_head].as_mut() {
                h_node.prev = Some(slot_idx);
            }
        }
        if let Some(node) = self.slots[slot_idx].as_mut() {
            node.prev = None;
            node.next = self.head;
        }
        self.head = Some(slot_idx);
    }

    fn unlink_slot(&mut self, slot_idx: usize) -> Option<LruNode> {
        let node = self.slots[slot_idx].take()?;
        match node.prev {
            Some(p) => {
                if let Some(p_node) = self.slots[p].as_mut() {
                    p_node.next = node.next;
                }
            }
            None => self.head = node.next,
        }
        match node.next {
            Some(n) => {
                if let Some(n_node) = self.slots[n].as_mut() {
                    n_node.prev = node.prev;
                }
            }
            None => self.tail = node.prev,
        }
        self.free_slots.push(slot_idx);
        Some(node)
    }
}

/// Compute aspect-preserving target dimensions bounded by `target_size` on the longest edge.
#[inline]
pub fn fit_dimensions(src_w: u32, src_h: u32, target_size: u32) -> (u32, u32) {
    let target_size = target_size.max(1);
    if src_w == 0 || src_h == 0 {
        return (1, 1);
    }
    let max_dim = src_w.max(src_h);
    if max_dim <= target_size {
        return (src_w, src_h);
    }
    let scale = target_size as f64 / max_dim as f64;
    let dst_w = ((src_w as f64 * scale).round() as u32).max(1);
    let dst_h = ((src_h as f64 * scale).round() as u32).max(1);
    (dst_w, dst_h)
}

/// Decode PNG/JPEG/WebP bytes, resize preserving aspect ratio via `fast_image_resize` SIMD,
/// swizzle RGBA -> BGRA in-place for Windows `DXGI_FORMAT_B8G8R8A8_UNORM`, and construct
/// `Arc<RenderImage>`. Returns `Ok(None)` cleanly when `cancel` is triggered.
pub fn decode_and_resize_to_render_image(
    bytes: &[u8],
    target_size: u32,
    cancel: Option<&AtomicBool>,
) -> anyhow::Result<Option<(Arc<RenderImage>, usize)>> {
    if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
        return Ok(None);
    }

    let decoded = image::load_from_memory(bytes)?;

    if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
        return Ok(None);
    }

    let src_rgba = decoded.into_rgba8();
    let (src_w, src_h) = src_rgba.dimensions();
    let (dst_w, dst_h) = fit_dimensions(src_w, src_h, target_size);

    let rgba_bytes = if (dst_w, dst_h) == (src_w, src_h) {
        src_rgba.into_raw()
    } else {
        let src_raw = src_rgba.into_raw();
        let src_fir = FirImageRef::new(src_w, src_h, &src_raw, PixelType::U8x4)?;
        let mut dst_fir = FirImage::new(dst_w, dst_h, PixelType::U8x4);
        let mut resizer = Resizer::new();
        let opts = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Bilinear));
        resizer.resize(&src_fir, &mut dst_fir, Some(&opts))?;
        dst_fir.into_vec()
    };

    if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
        return Ok(None);
    }

    let (render_img, byte_len) = rgba_buffer_to_render_image(dst_w, dst_h, rgba_bytes)?;
    Ok(Some((render_img, byte_len)))
}

/// Convert a decoded [`comfy_core::thumbnails::RgbaThumbnail`] into a DX11-swizzled
/// BGRA `Arc<RenderImage>` and its byte size via [`rgba_buffer_to_render_image`].
pub fn rgba_thumbnail_to_render_image(
    thumb: RgbaThumbnail,
) -> anyhow::Result<(Arc<RenderImage>, usize)> {
    rgba_buffer_to_render_image(thumb.width, thumb.height, thumb.pixels)
}

/// Default bounded concurrent decode count: `(available_parallelism / 2).clamp(2, 4)`.
pub fn max_decodes() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get() / 2)
        .unwrap_or(2)
        .clamp(2, 4)
}

#[derive(Debug)]
struct PermitState {
    active: usize,
    max_permits: usize,
}

/// Bounded concurrency semaphore for background image decoding (`max_decodes` = 2..4).
#[derive(Clone, Debug)]
pub struct DecodePermit {
    inner: Arc<(Mutex<PermitState>, Condvar)>,
}

impl Default for DecodePermit {
    fn default() -> Self {
        Self::new(max_decodes())
    }
}

impl DecodePermit {
    pub fn new(max_permits: usize) -> Self {
        Self {
            inner: Arc::new((
                Mutex::new(PermitState {
                    active: 0,
                    max_permits: max_permits.max(1),
                }),
                Condvar::new(),
            )),
        }
    }

    pub fn max_permits(&self) -> usize {
        self.inner.0.lock().unwrap().max_permits
    }

    pub fn active_count(&self) -> usize {
        self.inner.0.lock().unwrap().active
    }

    /// Try to acquire a decode permit without blocking.
    pub fn try_acquire(&self) -> Option<DecodePermitGuard> {
        let mut state = self.inner.0.lock().unwrap();
        if state.active < state.max_permits {
            state.active += 1;
            Some(DecodePermitGuard {
                inner: Arc::clone(&self.inner),
            })
        } else {
            None
        }
    }

    /// Block until a decode permit is available or `cancel` becomes true.
    pub fn acquire(&self, cancel: Option<&AtomicBool>) -> Option<DecodePermitGuard> {
        let mut state = self.inner.0.lock().unwrap();
        loop {
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                return None;
            }
            if state.active < state.max_permits {
                state.active += 1;
                return Some(DecodePermitGuard {
                    inner: Arc::clone(&self.inner),
                });
            }
            let (next_state, _) = self
                .inner
                .1
                .wait_timeout(state, Duration::from_millis(5))
                .unwrap();
            state = next_state;
        }
    }
}

/// RAII guard releasing a `DecodePermit` slot on drop.
pub struct DecodePermitGuard {
    inner: Arc<(Mutex<PermitState>, Condvar)>,
}

impl Drop for DecodePermitGuard {
    fn drop(&mut self) {
        let mut state = self.inner.0.lock().unwrap();
        state.active = state.active.saturating_sub(1);
        self.inner.1.notify_one();
    }
}

/// Deduplicates in-flight tile decodes and cancels tasks that scrolled off-screen,
/// pairing an [`AtomicBool`] with [`comfy_core::thumbnails::ThumbCancelToken`].
#[derive(Default)]
pub struct DecodeCoordinator {
    in_flight: HashMap<TextureKey, (Arc<AtomicBool>, ThumbCancelToken)>,
}

impl std::fmt::Debug for DecodeCoordinator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecodeCoordinator")
            .field("in_flight_len", &self.in_flight.len())
            .finish()
    }
}

impl DecodeCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn in_flight_len(&self) -> usize {
        self.in_flight.len()
    }

    /// Register an in-flight decode, returning `(AtomicBool, ThumbCancelToken)` or `None` if already running.
    pub fn register_paired(
        &mut self,
        key: TextureKey,
    ) -> Option<(Arc<AtomicBool>, ThumbCancelToken)> {
        if self.in_flight.contains_key(&key) {
            return None;
        }
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_token = ThumbCancelToken::new();
        self.in_flight
            .insert(key, (Arc::clone(&cancel_flag), cancel_token.clone()));
        Some((cancel_flag, cancel_token))
    }

    /// Register an in-flight decode, returning its cancellation flag or `None` if already running.
    pub fn register(&mut self, key: TextureKey) -> Option<Arc<AtomicBool>> {
        self.register_paired(key).map(|(flag, _)| flag)
    }

    /// Mark an in-flight decode as finished.
    pub fn finish(&mut self, key: &TextureKey) {
        self.in_flight.remove(key);
    }

    /// Cancel and remove any in-flight decode whose key is not in `keep_keys`,
    /// signalling both the [`AtomicBool`] and [`ThumbCancelToken`].
    pub fn cancel_outside(&mut self, keep_keys: &HashSet<TextureKey>) -> usize {
        let mut cancelled = 0usize;
        self.in_flight.retain(|key, (flag, token)| {
            if keep_keys.contains(key) {
                true
            } else {
                flag.store(true, Ordering::Release);
                token.cancel();
                cancelled += 1;
                false
            }
        });
        cancelled
    }
}

/// Shared state backing `MasonryGrid` across frames.
pub struct MasonryState {
    pub items: Vec<MasonryItem>,
    item_ids: Vec<u64>,
    items_version: u64,
    pub folder_epoch: u64,
    pub cols: usize,
    pub target_size: u32,
    pub layout: MasonryLayout,
    layout_width: f32,
    layout_cols: usize,
    layout_items_version: u64,
    pub scroll_handle: ScrollHandle,
    pub anchor_manager: ScrollAnchorManager,
    pub follow_index: Option<usize>,
    pub pending_reveal_index: Option<usize>,
    pub current_index: Option<usize>,
    pub selected_indices: HashSet<usize>,
    pub batch_range: Option<(usize, usize)>,
    pub compare_labels: HashMap<usize, SharedString>,
    pub is_triage_mode: bool,
    pub show_hover_actions: bool,
    pub workspace_focused: bool,
    pub hovered_index: Option<usize>,
    pub hovered_action: Option<TileQuickAction>,
    pub texture_cache: TextureLruCache,
    pub pending_drops: Vec<Arc<RenderImage>>,
    pub decode_permit: DecodePermit,
    pub decode_coordinator: DecodeCoordinator,
    pub last_painted_count: usize,
    pub last_visible_indices: Vec<usize>,
    pub last_viewport_height: f32,
    pub paint_cache_hits: u64,
    pub paint_cache_misses: u64,
}

impl MasonryState {
    pub fn new(
        items: Vec<MasonryItem>,
        cols: usize,
        max_cache_entries: usize,
        max_cache_bytes: usize,
    ) -> Self {
        let item_ids = items.iter().map(|it| it.id).collect();
        let mut selected_indices = HashSet::new();
        for (idx, item) in items.iter().enumerate() {
            if item.checked {
                selected_indices.insert(idx);
            }
        }
        Self {
            items,
            item_ids,
            items_version: 1,
            folder_epoch: 0,
            cols: cols.max(1),
            target_size: DEFAULT_TARGET_SIZE,
            layout: MasonryLayout::default(),
            layout_width: -1.0,
            layout_cols: 0,
            layout_items_version: 0,
            scroll_handle: ScrollHandle::new(),
            anchor_manager: ScrollAnchorManager::new(0),
            follow_index: None,
            pending_reveal_index: None,
            current_index: None,
            selected_indices,
            batch_range: None,
            compare_labels: HashMap::new(),
            is_triage_mode: false,
            show_hover_actions: true,
            workspace_focused: true,
            hovered_index: None,
            hovered_action: None,
            texture_cache: TextureLruCache::new(max_cache_entries, max_cache_bytes),
            pending_drops: Vec::new(),
            decode_permit: DecodePermit::default(),
            decode_coordinator: DecodeCoordinator::new(),
            last_painted_count: 0,
            last_visible_indices: Vec::new(),
            last_viewport_height: 0.0,
            paint_cache_hits: 0,
            paint_cache_misses: 0,
        }
    }

    /// Replace grid items; advancing `new_folder_epoch` triggers epoch scroll reset on next prepaint.
    pub fn set_items(&mut self, items: Vec<MasonryItem>, new_folder_epoch: Option<u64>) {
        self.item_ids = items.iter().map(|it| it.id).collect();
        self.selected_indices.clear();
        for (idx, item) in items.iter().enumerate() {
            if item.checked {
                self.selected_indices.insert(idx);
            }
        }
        self.items = items;
        self.hovered_index = None;
        self.hovered_action = None;
        self.items_version = self.items_version.wrapping_add(1);
        if let Some(epoch) = new_folder_epoch {
            self.folder_epoch = epoch;
        }
    }

    #[inline]
    pub fn items_version(&self) -> u64 {
        self.items_version
    }

    pub fn set_cols(&mut self, cols: usize) {
        self.cols = cols.max(1);
    }

    pub fn set_current_index(&mut self, index: Option<usize>) {
        self.current_index = index;
    }

    /// Schedule a one-shot nearest-edge scroll reveal for `index` on the next layout pass.
    pub fn request_reveal(&mut self, index: Option<usize>) {
        self.pending_reveal_index = index;
    }

    pub fn set_checked(&mut self, index: usize, checked: bool) {
        if let Some(item) = self.items.get_mut(index) {
            item.checked = checked;
            if checked {
                self.selected_indices.insert(index);
            } else {
                self.selected_indices.remove(&index);
            }
        }
    }

    pub fn toggle_checked(&mut self, index: usize) -> bool {
        let next = !self
            .items
            .get(index)
            .is_some_and(|it| it.checked || self.selected_indices.contains(&index));
        self.set_checked(index, next);
        next
    }

    pub fn set_all_checked(&mut self, checked: bool) {
        self.selected_indices.clear();
        for (idx, item) in self.items.iter_mut().enumerate() {
            item.checked = checked;
            if checked {
                self.selected_indices.insert(idx);
            }
        }
    }

    pub fn checked_indices(&self) -> Vec<usize> {
        let mut out: Vec<usize> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, it)| (it.checked || self.selected_indices.contains(&i)).then_some(i))
            .collect();
        out.sort_unstable();
        out
    }

    pub fn set_item_dims(&mut self, index: usize, width: u32, height: u32) {
        if let Some(item) = self.items.get_mut(index) {
            if item.width != width || item.height != height {
                item.width = width;
                item.height = height;
                self.items_version = self.items_version.wrapping_add(1);
            }
        }
    }

    pub fn set_item_error_detail(&mut self, index: usize, error: bool, reason: Option<String>) {
        if let Some(item) = self.items.get_mut(index) {
            item.error = error;
            item.error_reason = if error { reason } else { None };
        }
    }

    pub fn set_item_error(&mut self, index: usize, error: bool) {
        if let Some(item) = self.items.get_mut(index) {
            item.error = error;
            if !error {
                item.error_reason = None;
            }
        }
    }

    pub fn increment_item_retry(&mut self, index: usize) -> u8 {
        if let Some(item) = self.items.get_mut(index) {
            item.retry_count = item.retry_count.saturating_add(1);
            item.retry_count
        } else {
            u8::MAX
        }
    }

    pub fn reset_item_retry(&mut self, index: usize) {
        if let Some(item) = self.items.get_mut(index) {
            item.retry_count = 0;
            item.error = false;
            item.error_reason = None;
        }
    }

    pub fn set_batch_range(&mut self, range: Option<(usize, usize)>) {
        self.batch_range = range;
    }

    pub fn set_compare_labels(&mut self, labels: HashMap<usize, SharedString>) {
        self.compare_labels = labels;
    }

    pub fn set_compare_labels_by_path(&mut self, labels_by_path: &HashMap<String, SharedString>) {
        self.compare_labels.clear();
        if labels_by_path.is_empty() {
            return;
        }
        for (idx, item) in self.items.iter().enumerate() {
            if let Some(lbl) = labels_by_path.get(&item.path) {
                self.compare_labels.insert(idx, lbl.clone());
            }
        }
    }

    pub fn set_triage_mode(&mut self, triage: bool) {
        self.is_triage_mode = triage;
        if triage {
            self.follow_index = None;
        }
    }

    pub fn toggle_selected(&mut self, index: usize) {
        self.toggle_checked(index);
    }

    /// Insert a decoded texture into the bounded LRU and queue any evicted `RenderImage`s for `cx.drop_image`.
    pub fn insert_texture(
        &mut self,
        key: TextureKey,
        image: Arc<RenderImage>,
        byte_size: Option<usize>,
    ) {
        self.decode_coordinator.finish(&key);
        let evicted = self.texture_cache.insert(key, image, byte_size);
        self.pending_drops.extend(evicted);
    }

    /// Drain evicted `RenderImage`s and release their GPU atlas entries via `cx.drop_image`.
    pub fn flush_pending_drops(&mut self, window: &mut Window, cx: &mut App) -> usize {
        let count = self.pending_drops.len();
        for img in self.pending_drops.drain(..) {
            cx.drop_image(img, Some(window));
        }
        count
    }

    /// Recompute `MasonryLayout` only when `(width, cols, items_version)` changes and reconcile scroll anchor.
    pub fn ensure_layout(&mut self, width: f32, viewport_height: f32) {
        let width = width.max(1.0);
        let viewport_height = viewport_height.max(0.0);
        let epoch_changed = self.folder_epoch != self.anchor_manager.folder_epoch();
        let layout_dirty = (self.layout_width - width).abs() > 0.25
            || self.layout_cols != self.cols
            || self.layout_items_version != self.items_version;

        if layout_dirty {
            self.layout = MasonryLayout::compute_for_items(&self.items, width, self.cols, GAP);
            self.layout_width = width;
            self.layout_cols = self.cols;
            self.layout_items_version = self.items_version;
        }

        if layout_dirty || epoch_changed {
            let current_top = (-self.scroll_handle.offset().y.to_f64()).max(0.0) as f32;
            let next_top = self.anchor_manager.reconcile_scroll(
                self.folder_epoch,
                &self.layout,
                &self.item_ids,
                current_top,
                viewport_height,
                self.follow_index,
            );
            let current_x = self.scroll_handle.offset().x;
            self.scroll_handle
                .set_offset(point(current_x, px(-next_top)));
        }

        if viewport_height > 0.0 && !self.layout.is_empty() {
            if let Some(target_idx) = self.pending_reveal_index.take() {
                let clamped_idx = target_idx.min(self.layout.len() - 1);
                let current_top = (-self.scroll_handle.offset().y.to_f64()).max(0.0) as f32;
                let next_top = compute_nearest_edge_reveal(
                    &self.layout,
                    clamped_idx,
                    current_top,
                    viewport_height,
                    GAP,
                );
                let current_x = self.scroll_handle.offset().x;
                self.scroll_handle
                    .set_offset(point(current_x, px(-next_top)));
                self.anchor_manager
                    .record_anchor_at(&self.layout, &self.item_ids, next_top);
            }
        }
    }
}

/// Metrics returned by `run_masonry_benchmarks()`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MasonryBenchMetrics {
    pub layout_10k_ms: f64,
    pub layout_50k_ms: f64,
    pub visible_1000_queries_total_ms: f64,
    pub visible_query_us: f64,
    pub decode_resize_count: usize,
    pub decode_resize_total_ms: f64,
    pub decode_resize_avg_ms: f64,
    pub encode_sample_count: usize,
    pub encode_total_ms: f64,
    pub working_set_bytes: u64,
    pub private_bytes: u64,
}

/// Query OS process memory `(working_set_bytes, private_bytes)` via Win32 `GetProcessMemoryInfo`.
pub fn process_memory_bytes() -> (u64, u64) {
    #[cfg(target_os = "windows")]
    unsafe {
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        let handle = GetCurrentProcess();
        if GetProcessMemoryInfo(
            handle,
            (&mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
            pmc.cb,
        )
        .is_ok()
        {
            return (pmc.WorkingSetSize as u64, pmc.PrivateUsage as u64);
        }
        (0, 0)
    }
    #[cfg(not(target_os = "windows"))]
    {
        (0, 0)
    }
}

/// Generate `count` deterministic synthetic `MasonryItem`s with realistic AI-art aspect ratios.
pub fn generate_poc_items(count: usize) -> Vec<MasonryItem> {
    const DIMS: [(u32, u32); 7] = [
        (1024, 1024),
        (832, 1216),
        (1216, 832),
        (896, 1152),
        (1152, 896),
        (768, 1344),
        (1344, 768),
    ];
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let mut x = (i as u64).wrapping_add(0x9e3779b97f4a7c15);
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
        x ^= x >> 31;
        let (w, h) = DIMS[(x as usize) % DIMS.len()];
        out.push(MasonryItem::from_poc(
            (i as u64) + 1,
            1_700_000_000 + ((i as u64) % 10_000),
            w,
            h,
            (x & 0x00ff_ffff) as u32,
        ));
    }
    out
}

fn generate_rgba_pattern(width: u32, height: u32, seed: u64) -> RgbaImage {
    let mut img = RgbaImage::new(width, height);
    let r_bias = ((seed * 73) & 0xff) as u8;
    let g_bias = ((seed * 151) & 0xff) as u8;
    let b_bias = ((seed * 211) & 0xff) as u8;
    for (y, row) in img.rows_mut().enumerate() {
        for (x, px) in row.enumerate() {
            let r = r_bias.wrapping_add(((x * 3) & 0xff) as u8);
            let g = g_bias.wrapping_add(((y * 5) & 0xff) as u8);
            let b = b_bias.wrapping_add((((x ^ y) * 2) & 0xff) as u8);
            *px = image::Rgba([r, g, b, 255]);
        }
    }
    img
}

/// Generate encoded PNG bytes for synthetic tile/benchmark decoding.
pub fn generate_synthetic_png_bytes(width: u32, height: u32, seed: u64) -> anyhow::Result<Vec<u8>> {
    let rgba = generate_rgba_pattern(width, height, seed);
    let mut buf = Vec::new();
    let encoder = PngEncoder::new(Cursor::new(&mut buf));
    encoder.write_image(rgba.as_raw(), width, height, ExtendedColorType::Rgba8)?;
    Ok(buf)
}

/// Generate encoded JPEG bytes for synthetic tile/benchmark decoding.
pub fn generate_synthetic_jpeg_bytes(
    width: u32,
    height: u32,
    seed: u64,
) -> anyhow::Result<Vec<u8>> {
    let rgba = generate_rgba_pattern(width, height, seed);
    let rgb = image::DynamicImage::ImageRgba8(rgba).into_rgb8();
    let mut buf = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(Cursor::new(&mut buf), 85);
    encoder.encode(rgb.as_raw(), width, height, ExtendedColorType::Rgb8)?;
    Ok(buf)
}

/// Construct a solid-color BGRA `Arc<RenderImage>` directly for fast LRU/atlas tests.
pub fn generate_solid_render_image(width: u32, height: u32, bgra: [u8; 4]) -> Arc<RenderImage> {
    let img = RgbaImage::from_pixel(width.max(1), height.max(1), image::Rgba(bgra));
    Arc::new(RenderImage::new(smallvec![Frame::new(img)]))
}

/// Run Item 3 layout, visible-query, and real PNG/JPEG `fast_image_resize` -> BGRA `RenderImage` benchmarks.
pub fn run_masonry_benchmarks() -> MasonryBenchMetrics {
    let items_10k = generate_poc_items(10_000);
    let aspects_10k: Vec<f32> = items_10k.iter().map(MasonryItem::aspect_ratio).collect();
    let t0 = Instant::now();
    let layout_10k = MasonryLayout::compute(&aspects_10k, 1280.0, 5, GAP);
    let layout_10k_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let items_50k = generate_poc_items(50_000);
    let aspects_50k: Vec<f32> = items_50k.iter().map(MasonryItem::aspect_ratio).collect();
    let t1 = Instant::now();
    let _layout_50k = MasonryLayout::compute(&aspects_50k, 1280.0, 6, GAP);
    let layout_50k_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let max_top = (layout_10k.total_height - 800.0).max(0.0);
    let t2 = Instant::now();
    let mut accum = 0usize;
    for step in 0..1000 {
        let top = (step as f32 / 999.0) * max_top;
        let vis = layout_10k.visible_indices_with_overscan(top, 800.0);
        accum = accum.wrapping_add(vis.len());
    }
    let visible_1000_queries_total_ms = t2.elapsed().as_secs_f64() * 1000.0;
    let visible_query_us = (visible_1000_queries_total_ms * 1000.0) / 1000.0;
    std::hint::black_box(accum);

    let enc_start = Instant::now();
    let mut samples = Vec::new();
    for i in 0..2 {
        if let Ok(png) = generate_synthetic_png_bytes(512, 768, i as u64 + 1) {
            samples.push(png);
        }
        if let Ok(jpg) = generate_synthetic_jpeg_bytes(512, 768, i as u64 + 10) {
            samples.push(jpg);
        }
    }
    let encode_total_ms = enc_start.elapsed().as_secs_f64() * 1000.0;
    let encode_sample_count = samples.len();

    let dec_start = Instant::now();
    let mut decode_resize_count = 0usize;
    for bytes in &samples {
        if let Ok(Some((img, byte_len))) = decode_and_resize_to_render_image(bytes, 256, None) {
            std::hint::black_box((img.id, byte_len));
            decode_resize_count += 1;
        }
    }
    let decode_resize_total_ms = dec_start.elapsed().as_secs_f64() * 1000.0;
    let decode_resize_avg_ms = if decode_resize_count > 0 {
        decode_resize_total_ms / decode_resize_count as f64
    } else {
        0.0
    };

    let (working_set_bytes, private_bytes) = process_memory_bytes();

    MasonryBenchMetrics {
        layout_10k_ms,
        layout_50k_ms,
        visible_1000_queries_total_ms,
        visible_query_us,
        decode_resize_count,
        decode_resize_total_ms,
        decode_resize_avg_ms,
        encode_sample_count,
        encode_total_ms,
        working_set_bytes,
        private_bytes,
    }
}

/// Live PoC Item 3 verification summary invoked by `--poc-verify`.
pub fn verify_stub() -> PocItemStatus {
    let bench = run_masonry_benchmarks();
    let mut lru = TextureLruCache::new(16, 4 * 1024 * 1024);
    for i in 0..32u64 {
        let img = generate_solid_render_image(64, 64, [10, 20, 30, 255]);
        let _evicted = lru.insert(
            TextureKey {
                id: i + 1,
                mtime: 1,
                size: 0,
                target_size: 256,
            },
            img,
            None,
        );
    }

    let ok = bench.decode_resize_count == bench.encode_sample_count
        && bench.decode_resize_count > 0
        && lru.len() == 16
        && lru.eviction_count() == 16;

    let details = serde_json::json!({
        "bench": bench,
        "lru_len": lru.len(),
        "lru_eviction_count": lru.eviction_count(),
        "lru_current_bytes": lru.current_bytes(),
    });

    if ok {
        PocItemStatus::pass(
            3,
            "virtual_masonry_gpu_lru",
            "10k/50k masonry layout, binary-search visible_indices, bounded TextureLruCache, and SIMD BGRA RenderImage pipeline verified",
            details,
        )
    } else {
        PocItemStatus::fail(
            3,
            "virtual_masonry_gpu_lru",
            "masonry benchmark or LRU verification invariant failed",
            details,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{
        point, px, size, Context, IntoElement, Modifiers, MouseButton, Render, ScrollDelta,
        ScrollEvent, TestAppContext, VisualTestContext, Window,
    };
    use std::cell::RefCell;
    use std::rc::Rc;

    fn naive_visible_indices(layout: &MasonryLayout, top: f32, bottom: f32) -> Vec<usize> {
        if bottom < top {
            return Vec::new();
        }
        (0..layout.len())
            .filter(|&i| layout.y[i] + layout.h[i] >= top && layout.y[i] <= bottom)
            .collect()
    }

    #[test]
    fn test_masonry_layout_10k_visible_indices_parity_with_naive_scan() {
        let items = generate_poc_items(10_000);
        for cols in [1usize, 2, 4, 6, 8] {
            let layout = MasonryLayout::compute_for_items(&items, 1280.0, cols, GAP);
            assert_eq!(layout.len(), 10_000);
            assert_eq!(layout.columns.len(), cols);

            // Check per-column monotonic y invariant
            for col in &layout.columns {
                for pair in col.windows(2) {
                    let a = pair[0];
                    let b = pair[1];
                    assert!(layout.y[a] + layout.h[a] + GAP <= layout.y[b] + 1e-4);
                }
            }

            let mut seed: u64 = 0x1234_5678_9abc_def0 ^ (cols as u64);
            for trial in 0..24 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let top = match trial {
                    0 => -100.0,
                    1 => 0.0,
                    2 => layout.total_height + 50.0,
                    _ => ((seed >> 16) as f32 / u32::MAX as f32) * (layout.total_height + 200.0),
                };
                let span = if trial == 3 { -10.0 } else { 800.0 };
                let bottom = top + span;
                let fast = layout.visible_indices(top, bottom);
                let naive = naive_visible_indices(&layout, top, bottom);
                assert_eq!(
                    fast, naive,
                    "mismatch at cols={cols} trial={trial} top={top} bottom={bottom}"
                );
            }
        }
    }

    #[test]
    fn test_masonry_layout_hysteresis_and_anchor_at() {
        // 2 columns, width = 200, gap = 6 => col_width = (200 - 18)/2 = 91.0
        // Item 0 goes to col 0 (col_y[0] = 6 + 91*1.0 + 6 = 103.0)
        // Item 1 goes to col 1 (col_y[1] = 6 + 91*1.002 + 6 = 103.182)
        // Diff is 0.182 < 0.5px hysteresis, so Item 2 stays on col 0!
        let aspects = [1.0, 1.002, 1.0, 1.0];
        let layout = MasonryLayout::compute(&aspects, 200.0, 2, GAP);
        assert_eq!(layout.columns[0], vec![0, 2]);
        assert_eq!(layout.columns[1], vec![1, 3]);

        assert_eq!(layout.anchor_at(0.0), Some(0));
        // y[0] + h[0] = 97.0, y[1] + h[1] = 97.182, so at top=97.0 item 0 is past and item 1 is still visible.
        assert_eq!(layout.anchor_at(97.0), Some(1));
        assert_eq!(layout.anchor_at(103.0), Some(2));
        assert_eq!(layout.anchor_at(layout.total_height + 100.0), None);
    }

    #[test]
    fn test_scroll_anchor_manager_epoch_reset_and_resize_preserve() {
        let items = generate_poc_items(200);
        let ids: Vec<u64> = items.iter().map(|i| i.id).collect();
        let layout_a = MasonryLayout::compute_for_items(&items, 1000.0, 4, GAP);
        let mut mgr = ScrollAnchorManager::new(1);

        // Initial reconcile in epoch 1
        let top0 = mgr.reconcile_scroll(1, &layout_a, &ids, 0.0, 600.0, None);
        assert_eq!(top0, 0.0);

        // Simulate user scrolled to y = 900.0, then window resizes to 1200px wide (same epoch 1, unlocked)
        let anchor_idx = layout_a.anchor_at(900.0).expect("anchor exists");
        let anchor_offset_within_tile = 900.0 - layout_a.y[anchor_idx];
        let layout_b = MasonryLayout::compute_for_items(&items, 1200.0, 4, GAP);
        let preserved_top = mgr.reconcile_scroll(1, &layout_b, &ids, 900.0, 600.0, None);
        let expected = (layout_b.y[anchor_idx] + anchor_offset_within_tile)
            .clamp(0.0, (layout_b.total_height - 600.0).max(0.0));
        assert!((preserved_top - expected).abs() < 1e-3);

        // Folder/filter epoch changes to 2 while unlocked (e.g. Triage mode): MUST reset to 0.0!
        let new_items = generate_poc_items(150);
        let new_ids: Vec<u64> = new_items.iter().map(|i| i.id).collect();
        let layout_c = MasonryLayout::compute_for_items(&new_items, 1200.0, 4, GAP);
        let reset_top = mgr.reconcile_scroll(2, &layout_c, &new_ids, preserved_top, 600.0, None);
        assert_eq!(reset_top, 0.0);
    }

    #[test]
    fn test_texture_lru_cache_enforces_max_entries_and_max_bytes() {
        let k = |id: u64| TextureKey {
            id,
            mtime: 100,
            size: 0,
            target_size: 256,
        };
        // 10x10 RGBA = 400 bytes each. Max 3 entries, max 1000 bytes => byte cap allows at most 2 entries (800 <= 1000).
        let mut cache = TextureLruCache::new(3, 1000);
        let img1 = generate_solid_render_image(10, 10, [1, 2, 3, 255]);
        let img2 = generate_solid_render_image(10, 10, [4, 5, 6, 255]);
        let img3 = generate_solid_render_image(10, 10, [7, 8, 9, 255]);

        assert!(cache.insert(k(1), img1.clone(), None).is_empty());
        assert!(cache.insert(k(2), img2.clone(), None).is_empty());
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.current_bytes(), 800);

        // Touch k(1) so k(2) becomes LRU
        assert!(cache.get(&k(1)).is_some());
        assert_eq!(cache.hit_count(), 1);
        assert!(cache.get(&k(999)).is_none());
        assert_eq!(cache.miss_count(), 1);

        // Inserting k(3) (400B -> 1200B > 1000B) must evict k(2), retaining k(1) and k(3)
        let evicted = cache.insert(k(3), img3.clone(), None);
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].id, img2.id);
        assert!(!cache.contains(&k(2)));
        assert!(cache.contains(&k(1)));
        assert!(cache.contains(&k(3)));
        assert_eq!(cache.current_bytes(), 800);
        assert_eq!(cache.eviction_count(), 1);

        // Entry-count bound test: max 2 entries, generous bytes
        let mut entry_cache = TextureLruCache::new(2, 1024 * 1024);
        assert!(entry_cache.insert(k(1), img1.clone(), None).is_empty());
        assert!(entry_cache.insert(k(2), img2.clone(), None).is_empty());
        let ev2 = entry_cache.insert(k(3), img3.clone(), None);
        assert_eq!(ev2.len(), 1);
        assert_eq!(ev2[0].id, img1.id);
        assert_eq!(entry_cache.len(), 2);

        // Replacing an existing key returns the old RenderImage for drop_image
        let img3_new = generate_solid_render_image(10, 10, [11, 22, 33, 255]);
        let replaced = entry_cache.insert(k(3), img3_new, None);
        assert_eq!(replaced.len(), 1);
        assert_eq!(replaced[0].id, img3.id);
    }

    #[test]
    fn test_decode_and_resize_to_render_image_png_jpeg_and_cancel() {
        // Encode a solid red-dominant RGBA PNG (R=240, G=30, B=15, A=255) at 128x192
        let red_img = RgbaImage::from_pixel(128, 192, image::Rgba([240, 30, 15, 255]));
        let mut png_bytes = Vec::new();
        PngEncoder::new(Cursor::new(&mut png_bytes))
            .write_image(red_img.as_raw(), 128, 192, ExtendedColorType::Rgba8)
            .expect("encode png");

        // Cancelled token returns Ok(None) cleanly
        let cancel_true = AtomicBool::new(true);
        let cancelled = decode_and_resize_to_render_image(&png_bytes, 64, Some(&cancel_true))
            .expect("cancel check");
        assert!(cancelled.is_none());

        // Active decode + SIMD resize to target_size = 64 -> preserves 2:3 aspect => 43x64
        let cancel_false = AtomicBool::new(false);
        let (render_img, byte_len) =
            decode_and_resize_to_render_image(&png_bytes, 64, Some(&cancel_false))
                .expect("decode png")
                .expect("not cancelled");
        let sz = render_img.size(0);
        assert_eq!(sz.width.0, 43);
        assert_eq!(sz.height.0, 64);
        assert_eq!(byte_len, 43 * 64 * 4);

        // Verify RGBA -> BGRA swizzle (B=15 at index 0, G=30 at index 1, R=240 at index 2)
        let bytes = render_img.as_bytes(0).expect("frame 0 bytes");
        assert!(
            bytes[0] < 30 && bytes[2] > 220,
            "expected BGRA order, got {:?}",
            &bytes[0..4]
        );
        assert_eq!(bytes[3], 255);

        // Also test JPEG path
        let jpg_bytes = generate_synthetic_jpeg_bytes(200, 100, 7).expect("encode jpeg");
        let (jpg_render, jpg_len) = decode_and_resize_to_render_image(&jpg_bytes, 100, None)
            .expect("decode jpeg")
            .expect("decoded");
        assert_eq!(jpg_render.size(0).width.0, 100);
        assert_eq!(jpg_render.size(0).height.0, 50);
        assert_eq!(jpg_len, 100 * 50 * 4);
    }

    #[test]
    fn test_decode_permit_concurrency_and_cancel() {
        let permit = DecodePermit::new(2);
        let g1 = permit.try_acquire().expect("first permit");
        let g2 = permit.try_acquire().expect("second permit");
        assert_eq!(permit.active_count(), 2);
        assert!(permit.try_acquire().is_none());

        let cancelled = AtomicBool::new(true);
        assert!(permit.acquire(Some(&cancelled)).is_none());

        drop(g1);
        assert_eq!(permit.active_count(), 1);
        let g3 = permit.try_acquire().expect("re-acquired permit");
        assert_eq!(permit.active_count(), 2);
        drop(g2);
        drop(g3);
        assert_eq!(permit.active_count(), 0);
    }

    #[test]
    fn test_run_masonry_benchmarks_and_process_memory() {
        let metrics = run_masonry_benchmarks();
        assert!(metrics.layout_10k_ms >= 0.0 && metrics.layout_10k_ms.is_finite());
        assert!(metrics.layout_50k_ms >= 0.0 && metrics.layout_50k_ms.is_finite());
        assert!(metrics.visible_query_us >= 0.0 && metrics.visible_query_us.is_finite());
        assert_eq!(metrics.decode_resize_count, metrics.encode_sample_count);
        assert!(metrics.decode_resize_count >= 4);

        let (ws, priv_bytes) = process_memory_bytes();
        #[cfg(target_os = "windows")]
        {
            assert!(ws > 0, "expected non-zero Windows WorkingSetSize");
            assert!(priv_bytes > 0, "expected non-zero Windows PrivateUsage");
        }
    }

    struct MasonryTestView {
        state: Rc<RefCell<MasonryState>>,
    }

    impl Render for MasonryTestView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            MasonryGrid::new("poc-masonry-grid", Rc::clone(&self.state))
        }
    }

    #[gpui_kit::test]
    fn test_masonry_grid_10k_virtualization_and_scroll_and_epoch_reset(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        let items = generate_poc_items(10_000);
        let state = Rc::new(RefCell::new(MasonryState::new(
            items,
            5,
            DEFAULT_MAX_CACHE_ENTRIES,
            DEFAULT_MAX_CACHE_BYTES,
        )));

        let window_handle = cx.open_window(size(px(1280.), px(800.)), {
            let state = Rc::clone(&state);
            move |_window, _cx| MasonryTestView { state }
        });
        let mut vcx = VisualTestContext::from_window(window_handle.into(), cx);
        vcx.run_until_parked();

        // Initial frame at scroll = 0: only visible + overscan tiles are painted (< 100 out of 10,000)
        let (initial_painted, initial_first_idx, initial_offset_y) = {
            let s = state.borrow();
            (
                s.last_painted_count,
                s.last_visible_indices
                    .first()
                    .copied()
                    .unwrap_or(usize::MAX),
                s.scroll_handle.offset().y,
            )
        };
        assert!(
            initial_painted > 0 && initial_painted < 100,
            "expected virtualized tile count < 100, got {initial_painted}"
        );
        assert_eq!(initial_first_idx, 0);
        assert_eq!(initial_offset_y, px(0.0));

        // Simulate ScrollWheel / ScrollEvent downward inside the grid viewport
        vcx.simulate_event(ScrollEvent {
            position: point(px(400.), px(400.)),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-3000.0))),
            ..Default::default()
        });
        vcx.run_until_parked();

        let (scrolled_painted, scrolled_first_idx, scrolled_offset_y) = {
            let s = state.borrow();
            (
                s.last_painted_count,
                s.last_visible_indices.first().copied().unwrap_or(0),
                s.scroll_handle.offset().y,
            )
        };
        assert!(
            scrolled_offset_y < px(0.0),
            "expected negative scroll offset after downward wheel, got {scrolled_offset_y:?}"
        );
        assert!(
            scrolled_painted > 0 && scrolled_painted < 100,
            "expected virtualized tile count < 100 after scroll, got {scrolled_painted}"
        );
        assert!(
            scrolled_first_idx > 10,
            "expected visible range to shift past index 10, got {scrolled_first_idx}"
        );

        // Bump folder_epoch (unlocked): must reset scroll offset back to 0 and render from top
        let next_items = generate_poc_items(5_000);
        window_handle
            .update(cx, |_view, window, cx| {
                state.borrow_mut().set_items(next_items, Some(1));
                window.refresh();
                cx.notify();
            })
            .expect("update window");
        vcx.run_until_parked();

        let (reset_painted, reset_first_idx, reset_offset_y) = {
            let s = state.borrow();
            (
                s.last_painted_count,
                s.last_visible_indices
                    .first()
                    .copied()
                    .unwrap_or(usize::MAX),
                s.scroll_handle.offset().y,
            )
        };
        assert_eq!(reset_offset_y, px(0.0));
        assert_eq!(reset_first_idx, 0);
        assert!(reset_painted > 0 && reset_painted < 100);
    }

    #[gpui_kit::test]
    fn test_masonry_grid_texture_lru_eviction_drops_atlas_entries(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        let items = generate_poc_items(8);
        let state = Rc::new(RefCell::new(MasonryState::new(
            items.clone(),
            4,
            4,
            64 * 1024 * 1024,
        )));

        let mut initial_imgs = Vec::new();
        for (i, item) in items.iter().take(4).enumerate() {
            let img = generate_solid_render_image(32, 32, [10 + i as u8, 50, 200, 255]);
            state.borrow_mut().insert_texture(
                item.texture_key(DEFAULT_TARGET_SIZE),
                img.clone(),
                None,
            );
            initial_imgs.push(img);
        }

        let window_handle = cx.open_window(size(px(1000.), px(700.)), {
            let state = Rc::clone(&state);
            move |_window, _cx| MasonryTestView { state }
        });
        let mut vcx = VisualTestContext::from_window(window_handle.into(), cx);
        vcx.run_until_parked();

        // All 4 initial textures must now reside in the window's sprite atlas
        vcx.update(|window, _cx| {
            for img in &initial_imgs {
                assert!(
                    window.has_image_atlas_entry(img),
                    "expected initial image {:?} in sprite atlas",
                    img.id
                );
            }
        });

        // Insert 4 more distinct textures (max_entries=4 -> evicts initial_imgs into pending_drops)
        let mut retained_imgs = Vec::new();
        for (i, item) in items.iter().skip(4).take(4).enumerate() {
            let img = generate_solid_render_image(32, 32, [200, 80 + i as u8, 20, 255]);
            state.borrow_mut().insert_texture(
                item.texture_key(DEFAULT_TARGET_SIZE),
                img.clone(),
                None,
            );
            retained_imgs.push(img);
        }
        assert_eq!(state.borrow().texture_cache.eviction_count(), 4);
        assert_eq!(state.borrow().pending_drops.len(), 4);

        // Trigger redraw so MasonryGrid::paint drains pending_drops via cx.drop_image & paints retained_imgs
        window_handle
            .update(cx, |_view, window, cx| {
                window.refresh();
                cx.notify();
            })
            .expect("refresh window");
        vcx.run_until_parked();

        vcx.update(|window, _cx| {
            for evicted in &initial_imgs {
                assert!(
                    !window.has_image_atlas_entry(evicted),
                    "evicted image {:?} leaked in sprite atlas!",
                    evicted.id
                );
            }
            for retained in &retained_imgs {
                assert!(
                    window.has_image_atlas_entry(retained),
                    "retained image {:?} missing from sprite atlas!",
                    retained.id
                );
            }
        });
    }

    #[test]
    fn test_masonry_state_checked_sync_dims_anchor_and_compare_labels() {
        let mut items = generate_poc_items(20);
        items[1].path = "C:/img/one.png".to_string();
        items[2].path = "C:/img/two.png".to_string();
        let mut state = MasonryState::new(items, 2, 16, 4 * 1024 * 1024);

        state.set_checked(1, true);
        assert!(state.items[1].checked);
        assert_eq!(state.checked_indices(), vec![1]);
        state.toggle_selected(1);
        assert!(!state.items[1].checked);
        assert!(state.checked_indices().is_empty());

        state.set_all_checked(true);
        assert_eq!(state.checked_indices().len(), 20);
        state.set_all_checked(false);
        assert!(state.checked_indices().is_empty());

        let mut labels = HashMap::new();
        labels.insert("C:/img/one.png".to_string(), SharedString::from("A"));
        labels.insert("C:/img/two.png".to_string(), SharedString::from("B"));
        state.set_compare_labels_by_path(&labels);
        assert_eq!(
            state.compare_labels.get(&1).map(SharedString::as_ref),
            Some("A")
        );
        assert_eq!(
            state.compare_labels.get(&2).map(SharedString::as_ref),
            Some("B")
        );

        // Triage mode clears follow_index for direct scroll control
        state.follow_index = Some(5);
        state.set_triage_mode(true);
        assert!(state.is_triage_mode);
        assert_eq!(state.follow_index, None);

        // Async dimension arrival updates items_version and preserves scroll anchor
        state.ensure_layout(600.0, 400.0);
        state.scroll_handle.set_offset(point(px(0.0), px(-300.0)));
        let v_before = state.items_version;
        state.set_item_dims(0, 1024, 2048);
        assert_ne!(state.items_version, v_before);
        state.ensure_layout(600.0, 400.0);
        assert!(state.scroll_handle.offset().y <= px(0.0));
    }

    #[gpui_kit::test]
    fn test_masonry_grid_hover_quick_actions_and_context_menu(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        let items = generate_poc_items(4);
        let state = Rc::new(RefCell::new(MasonryState::new(
            items,
            2,
            16,
            4 * 1024 * 1024,
        )));
        let recorded_action: Rc<RefCell<Option<(usize, TileQuickAction)>>> =
            Rc::new(RefCell::new(None));
        let recorded_ctx: Rc<RefCell<Option<usize>>> = Rc::new(RefCell::new(None));

        struct QuickActionTestView {
            state: Rc<RefCell<MasonryState>>,
            recorded_action: Rc<RefCell<Option<(usize, TileQuickAction)>>>,
            recorded_ctx: Rc<RefCell<Option<usize>>>,
        }

        impl Render for QuickActionTestView {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let act_out = Rc::clone(&self.recorded_action);
                let ctx_out = Rc::clone(&self.recorded_ctx);
                MasonryGrid::new("quick-action-masonry", Rc::clone(&self.state))
                    .on_quick_action(move |idx, _item, action, _window, _cx| {
                        *act_out.borrow_mut() = Some((idx, action));
                    })
                    .on_tile_context_menu(move |idx, _item, _pos, _window, _cx| {
                        *ctx_out.borrow_mut() = Some(idx);
                    })
            }
        }

        let window_handle = cx.open_window(size(px(800.), px(600.)), {
            let state = Rc::clone(&state);
            let recorded_action = Rc::clone(&recorded_action);
            let recorded_ctx = Rc::clone(&recorded_ctx);
            move |_w, _cx| QuickActionTestView {
                state,
                recorded_action,
                recorded_ctx,
            }
        });
        let mut vcx = VisualTestContext::from_window(window_handle.into(), cx);
        vcx.run_until_parked();

        // Compute screen bounds of tile 0 and click its Keep quick-action pill
        let tile0_bounds = gpui_kit::Bounds::new(
            point(
                px(state.borrow().layout.x[0]),
                px(state.borrow().layout.y[0]),
            ),
            gpui_kit::size(
                px(state.borrow().layout.col_width),
                px(state.borrow().layout.h[0]),
            ),
        );
        let (keep_rect, _trash_rect) =
            crate::elements::masonry_grid::quick_action_rects(tile0_bounds)
                .expect("tile 0 large enough for quick action pills");

        vcx.simulate_mouse_move(keep_rect.center(), None, Modifiers::none());
        vcx.simulate_mouse_down(keep_rect.center(), MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_up(keep_rect.center(), MouseButton::Left, Modifiers::none());
        assert_eq!(*recorded_action.borrow(), Some((0, TileQuickAction::Keep)));

        // Right-click tile 0 center invokes context menu callback
        vcx.simulate_mouse_down(tile0_bounds.center(), MouseButton::Right, Modifiers::none());
        vcx.simulate_mouse_up(tile0_bounds.center(), MouseButton::Right, Modifiers::none());
        assert_eq!(*recorded_ctx.borrow(), Some(0));
    }

    #[gpui_kit::test]
    fn test_masonry_grid_incremental_set_item_dims_preserves_sticky_scroll_anchor(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);

        let items: Vec<MasonryItem> = (0..120)
            .map(|i| MasonryItem::from_poc((i as u64) + 1, 100, 0, 0, 0))
            .collect();
        let state = Rc::new(RefCell::new(MasonryState::new(
            items,
            4,
            DEFAULT_MAX_CACHE_ENTRIES,
            DEFAULT_MAX_CACHE_BYTES,
        )));

        let window_handle = cx.open_window(size(px(1000.), px(600.)), {
            let state = Rc::clone(&state);
            move |_w, _cx| MasonryTestView { state }
        });
        let vcx = VisualTestContext::from_window(window_handle.into(), cx);
        vcx.run_until_parked();

        // Scroll to 1200.0 and record initial anchor & pixel offset within anchor tile
        window_handle
            .update(cx, |_v, window, cx| {
                state
                    .borrow_mut()
                    .scroll_handle
                    .set_offset(point(px(0.0), px(-1200.0)));
                window.refresh();
                cx.notify();
            })
            .expect("scroll to 1200");
        vcx.run_until_parked();

        let (scroll_before, anchor_idx, off_before) = {
            let s = state.borrow();
            let sb = (-s.scroll_handle.offset().y.to_f64()).max(0.0) as f32;
            let idx = s.layout.anchor_at(sb).expect("anchor at 1200.0");
            (sb, idx, sb - s.layout.y[idx])
        };
        assert!((scroll_before - 1200.0).abs() < 1.0);
        assert!(anchor_idx > 0);

        // Incrementally update item dims for 0..anchor_idx with frame refreshes between updates
        let varied_dims = [(768u32, 1344u32), (1344, 768), (832, 1216), (1216, 832)];
        for i in 0..anchor_idx {
            let (w, h) = varied_dims[i % varied_dims.len()];
            window_handle
                .update(cx, |_v, window, cx| {
                    state.borrow_mut().set_item_dims(i, w, h);
                    window.refresh();
                    cx.notify();
                })
                .expect("incremental set_item_dims");
            vcx.run_until_parked();
        }

        let (scroll_after, y_after) = {
            let s = state.borrow();
            let sa = (-s.scroll_handle.offset().y.to_f64()).max(0.0) as f32;
            (sa, s.layout.y[anchor_idx])
        };
        let off_after = scroll_after - y_after;
        assert!(
            (off_after - off_before).abs() < 1.0,
            "expected sticky anchor offset preserved (< 1.0px drift): anchor_idx={anchor_idx}, scroll_before={scroll_before}, scroll_after={scroll_after}, y_after={y_after}, off_before={off_before}, off_after={off_after}"
        );
    }

    #[test]
    fn test_masonry_decode_coordinator_pairs_thumb_cancel_and_swizzles_rgba() {
        let mut coord = DecodeCoordinator::new();
        let k1 = TextureKey {
            id: 1,
            mtime: 10,
            size: 0,
            target_size: 256,
        };
        let k2 = TextureKey {
            id: 2,
            mtime: 20,
            size: 0,
            target_size: 256,
        };
        let (flag1, tok1) = coord.register_paired(k1).expect("register k1");
        let (flag2, tok2) = coord.register_paired(k2).expect("register k2");
        assert!(coord.register_paired(k1).is_none());
        assert_eq!(coord.in_flight_len(), 2);

        let keep: HashSet<TextureKey> = [k1].into_iter().collect();
        let cancelled = coord.cancel_outside(&keep);
        assert_eq!(cancelled, 1);
        assert!(!flag1.load(Ordering::Acquire));
        assert!(!tok1.is_cancelled());
        assert!(flag2.load(Ordering::Acquire));
        assert!(tok2.is_cancelled());
        assert_eq!(coord.in_flight_len(), 1);
        coord.finish(&k1);
        assert_eq!(coord.in_flight_len(), 0);

        let thumb = RgbaThumbnail {
            width: 2,
            height: 2,
            pixels: vec![
                250, 10, 20, 255, // pixel 0: R=250, G=10, B=20, A=255
                250, 10, 20, 255, 250, 10, 20, 255, 250, 10, 20, 255,
            ],
            cache_path: None,
        };
        let (render_img, byte_len) =
            rgba_thumbnail_to_render_image(thumb).expect("swizzle RgbaThumbnail");
        assert_eq!(byte_len, 16);
        let bytes = render_img.as_bytes(0).expect("frame bytes");
        assert_eq!(&bytes[0..4], &[20, 10, 250, 255]);
    }

    #[test]
    fn test_compute_nearest_edge_reveal_and_one_shot_manual_scroll_preservation() {
        let items = generate_poc_items(40);
        let mut state = MasonryState::new(items, 2, 16, 4 * 1024 * 1024);
        let viewport_w = 280.0;
        let viewport_h = 360.0;

        state.ensure_layout(viewport_w, viewport_h);
        assert!(state.layout.total_height > viewport_h * 3.0);

        // Tile 0 is already visible at scroll_top=0 -> stays 0 without jitter.
        assert_eq!(
            compute_nearest_edge_reveal(&state.layout, 0, 0.0, viewport_h, GAP),
            0.0
        );

        // One-shot reveal of deep tile 30 scrolls downward so tile 30 is fully in viewport.
        state.request_reveal(Some(30));
        state.ensure_layout(viewport_w, viewport_h);
        assert_eq!(state.pending_reveal_index, None);
        let top_after_down = (-state.scroll_handle.offset().y.to_f64()) as f32;
        assert!(top_after_down > 0.0);
        assert!(state.layout.y[30] >= top_after_down - 0.5);
        assert!(state.layout.y[30] + state.layout.h[30] <= top_after_down + viewport_h + 0.5);

        // One-shot reveal back to tile 0 scrolls upward to 0.
        state.request_reveal(Some(0));
        state.ensure_layout(viewport_w, viewport_h);
        let top_after_up = (-state.scroll_handle.offset().y.to_f64()) as f32;
        assert_eq!(top_after_up, 0.0);

        // Manual user scroll down is preserved across subsequent async `set_item_dims` updates.
        state.scroll_handle.set_offset(point(px(0.0), px(-300.0)));
        state.set_item_dims(0, 1024, 1536);
        state.ensure_layout(viewport_w, viewport_h);
        let top_after_dims = (-state.scroll_handle.offset().y.to_f64()) as f32;
        assert!(
            top_after_dims > 200.0,
            "manual scroll must not snap back to current_index=0 (got {top_after_dims})"
        );
    }

    #[test]
    fn test_stable_image_id_prevents_same_second_batch_texture_collision_and_tracks_anchor() {
        // 4 images saved in the same second with identical file sizes (ComfyUI batch scenario).
        let paths = [
            "E:/out/batch_0001.png",
            "E:/out/batch_0002.png",
            "E:/out/batch_0003.png",
            "E:/out/batch_0004.png",
        ];
        let make_item = |p: &str| {
            let mut it = MasonryItem::new(stable_image_id(p), p, p, 1_700_000_000, 832, 1216);
            it.size = 512_000;
            it
        };
        let items_before: Vec<MasonryItem> = paths.iter().map(|p| make_item(p)).collect();
        let mut cache = TextureLruCache::new(16, 4 * 1024 * 1024);
        let imgs: Vec<Arc<RenderImage>> = (0..4u8)
            .map(|i| generate_solid_render_image(8, 8, [i * 50, 20, 30, 255]))
            .collect();
        for (it, img) in items_before.iter().zip(imgs.iter()) {
            cache.insert(it.texture_key(256), img.clone(), None);
        }

        // Delete item 0 -> remaining items shift indices 1..3 down to 0..2.
        let items_after: Vec<MasonryItem> = paths[1..].iter().map(|p| make_item(p)).collect();
        for (new_idx, it) in items_after.iter().enumerate() {
            let hit = cache
                .get(&it.texture_key(256))
                .expect("surviving item must hit its own cached texture");
            assert_eq!(
                hit.id,
                imgs[new_idx + 1].id,
                "item {} must not collide with deleted item 0's texture",
                it.path
            );
        }

        // Case-insensitive and separator-normalized stability
        assert_eq!(
            stable_image_id(r"e:\OUT\batch_0002.png"),
            stable_image_id("E:/out/batch_0002.png")
        );

        // ScrollAnchorManager tracks surviving anchor item by stable ID after deleting an earlier tile
        let layout_a = MasonryLayout::compute_for_items(&items_before, 400.0, 1, GAP);
        let ids_a: Vec<u64> = items_before.iter().map(|i| i.id).collect();
        let mut mgr = ScrollAnchorManager::new(1);
        let anchor_scroll = layout_a.y[2] + 10.0;
        let _ = mgr.reconcile_scroll(1, &layout_a, &ids_a, anchor_scroll, 300.0, None);

        let layout_b = MasonryLayout::compute_for_items(&items_after, 400.0, 1, GAP);
        let ids_b: Vec<u64> = items_after.iter().map(|i| i.id).collect();
        let reconciled = mgr.reconcile_scroll(1, &layout_b, &ids_b, anchor_scroll, 300.0, None);
        // Old index 2 (batch_0003) moved to index 1 in layout_b; scroll must follow layout_b.y[1] + 10.0
        let expected = (layout_b.y[1] + 10.0).clamp(0.0, (layout_b.total_height - 300.0).max(0.0));
        assert!(
            (reconciled - expected).abs() < 1e-2,
            "expected anchor to track batch_0003 at {expected}, got {reconciled}"
        );
    }
}
