# ComfyView

ComfyView is a local-first AI art image library browser and prompt curation studio spanning a native desktop workstation and a mobile companion feed.

## Surfaces

**Desktop Workspace**:
The native multi-panel workstation where creators browse, inspect, compare, and curate local or NAS image libraries and prompts.
_Avoid_: Web app, page

**Mobile Feed**:
The browser-based companion surface for swipe curation, grid browsing, and live slideshow monitoring from phones or tablets.
_Avoid_: Mobile app

## Curation & Views

**Triage**:
The full-width grid mode dedicated to rapid multi-image selection, **Keep**, and **Trash** curation without side panels.
_Avoid_: Peaking

**Keep**:
A reversible curation action that moves selected images into the folder's `_Keep` collection and records an undo entry.
_Avoid_: Bookmark, favorite

**Trash**:
A reversible curation action that moves selected images into the folder's `_Trash` holding folder so they can be restored via Undo.
_Avoid_: Delete, permanent delete

**Permanent Delete**:
An irreversible action inside `_Trash` that removes image files from disk after explicit confirmation through a **Confirmation Dialog**.
_Avoid_: Trash, soft delete

## Layered UI

**Overlay**:
A non-destructive tool workspace (`Prompt Studio`, `Image Tools`, `Settings`, `Open Folder`, `Tag Refiner`) layered above the **Desktop Workspace** that can be dismissed with `Esc` without losing library context.
_Avoid_: Alert modal, popup

**Confirmation Dialog**:
A blocking modal prompt required before executing **Permanent Delete** or batch folder mutations (`Auto-Classify`, `Move NSFW`, `Move to NAS`).
_Avoid_: Overlay, toast
