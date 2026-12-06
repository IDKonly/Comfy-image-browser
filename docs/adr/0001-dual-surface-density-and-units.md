# Dual-Surface Spatial Density and Units

ComfyView splits spatial units and minimum hit-target rules across its two UI surfaces rather than enforcing web-only `rem` and uniform `32px` sizing everywhere. **Desktop Workspace** (`apps/comfyview-gpui`) keeps logical `px()` DIPs—which scale natively with Windows OS DPI (`125%`/`150%`/`200%`) via Direct3D 11.1—and applies a tiered `Compact` density (`20–28px` height and `4px` gaps for dense viewer toolbars, secondary header controls, and virtualized tag chips; `>= 28–32px` height and `>= 8px` gaps around modal footers, standalone empty-state CTAs, and **Trash**/**Permanent Delete** controls). **Mobile Feed** (`crates/mobile-core/src/mobile_index.html`) keeps CSS `rem` tokens and `40–48px` touch targets (using transparent `::before` expansion where compact bars sit near grid tiles).

## Considered Options

- **Uniform `rems()` and `>= 32px` / `>= 8px` across GPUI**: Rejected because inflating every toolbar pill, zoom button, and `TagPickerGrid` chip shrinks the image canvas on FHD/QHD screens and adds high churn without solving a real Windows DPI scaling gap.
- **Unrestricted `Compact` everywhere**: Rejected because crowded destructive actions (**Keep** beside **Trash**/**Permanent Delete**) and mobile action bars increase accidental taps/clicks.

## Consequences

- Future UI reviews and agents must judge `apps/comfyview-gpui` against the tiered **Desktop Workspace** rules in [docs/ux_guidelines.md](../ux_guidelines.md) rather than rewriting `px()` to `rems()` or enlarging every `Button::small()`/`xsmall()` control.
- Mobile SPA additions in `crates/mobile-core/src/mobile_index.html` must continue using `rem` spacing and `>= 40–48px` touch targets.
