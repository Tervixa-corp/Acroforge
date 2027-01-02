# AcroForge Design System — v2.0 (Anti-AI-Slop Specification)

> **Status:** Implementation-Ready Mandate  
> **Brand:** Tervixa Forge (`Tervixa.corp`) · `https://forge.tervixa.in`  
> **Target Stack:** Native Rust + Slint `1.19` (`femtovg` + `software` renderers, zero WebView/Electron)  
> **Scope:** Every view, capsule, drawer, rail, card, modal, form control, menu, banner, and status surface in `crates/ui/src/theme.slint`, `crates/ui/src/main.slint`, and `crates/ui/build.rs`.

---

## 1. Design North Star & Audit of v1.0 Defects

AcroForge v2.0 replaces generic dark-SaaS / wireframe "AI slop" with a calm, tactile, instrument-grade desktop studio anchored strictly in three proven references:

1. **Meta Desktop / Messenger / WhatsApp Desktop / Meta AI (Muse):** Generous semantic rounded corners on a `4px` grid, full-capsule pills (`self.height / 2`) for action chips, search bars, badges, and toolbars, strict concentric rounding math, and soft capsule spacing.
2. **Google Material 3 Expressive (M3E):** Tiered tonal surface elevation (`canvas < container-low < container < container-high < container-highest`) replacing edge-to-edge `1px` wireframe divider soup, floating capsule toolbars, segmented pill controls, and an emphasized optical type hierarchy.
3. **Figma UI3 / Linear / Craft Docs / Raycast:** **ZERO gradients anywhere.** Flat matte tonal surfaces only. Floating island panels hovering over a calm canvas separated by airy `8px–12px` gutters. **ONE** calm Tervixa cobalt accent with restrained neutral hairline borders only where floating separation needs subtle definition.

### Audited v1.0 Defects Eliminated by This Specification

Inspected directly from `acroforge_home.png`, `acroforge_workbench.png`, `crates/ui/src/theme.slint`, `crates/ui/src/main.slint`, and `crates/ui/build.rs`:

| # | Current Defect (Location) | v2.0 Resolution |
|---|---|---|
| 1 | Purple/blue neon gradients (`@linear-gradient`) on AF logo (`main.slint:398`), Home Hero (`main.slint:895`), and About AF mark (`main.slint:2338`) | **Removed completely.** Solid flat matte tonal surfaces + single flat Tervixa cobalt brand mark |
| 2 | Rainbow neon icon boxes across 8 Home cards (`main.slint:947-1006`) and 13 Left Drawer tool rows (`main.slint:1142-1160`) | Neutral tonal icon wells (`surface-container-high`) with calm monochrome glyphs; single Tervixa cobalt tint only on hover/active |
| 3 | Edge-to-edge `1px` `#34343c` divider soup slicing Workbench into docked boxes (top bar, toolbar, drawer headers, rails, status bar) | Floating island panels (`r=20px`) & capsules (`r=self.height/2`) separated by `10px` canvas gutters |
| 4 | Sharp `5px–10px` corners on buttons (`r=6px`), tabs (`r=6px`), cards (`r=10px`), hero (`r=14px`), modals (`r=12px`) | Semantic `4px` grid: inputs `12px`, inner cards `12px–14px`, islands `20px`, hero/modals `24px`, pills/capsules `self.height / 2` |
| 5 | **Critical Clipping:** `"Print Production"` subtitle `"Preflight, marks, gray, hairlines"` sliced vertically at bottom of Left Drawer; `"Measure Tools"` hidden off-edge | Explicit `ScrollView` `content-height` binding + `min-height: 0px` + `padding-bottom: 28px` + visible slim rounded scrollbar thumb |
| 6 | Harsh electric `#1757f4` `1px–2px` border boxes on Home `Edit PDF` card and Right Pages `Page 1` thumbnail | Soft tonal active fill (`accent-soft`) + restrained `1.5px` calm `accent-focus` ring |
| 7 | System fallback font + unaligned proportional readouts + unsupported `font-weight: 800` (`main.slint:403,595,2339`) | Bundled static `Inter` (`400/500/600/700`) + `JetBrains Mono` (`400/500`); all `800` weights snapped to `700` |
| 8 | Hardcoded `"fluent-dark"` in `crates/ui/build.rs:3` creates dark "black-hole" `LineEdit`/`ComboBox`/`CheckBox` widgets in Light Mode | Switch `build.rs` to `"fluent"` + sync `Palette.color-scheme` + author custom matte tonal `AfInput`, `AfComboBox`, `AfCheckBox`, `AfScrollView` |
| 9 | Hero buttons stretched edge-to-edge across the entire card width (`main.slint:927-930`) | Hug-content horizontal pill action chips (`h=40px, r=20px`), `alignment: start` |
| 10 | Recent Documents rendered as separate floating bordered rectangles | Grouped inside one cohesive `surface-container` island (`r=20px, pad=8px`) with pill-like `r=12px` tonal hover rows |
| 11 | Undifferentiated flat toolbar strip with 6 vertical `1px` dividers and no visual grouping | Floating capsule toolbar with quiet tonal dividers and segmented View pill (`Single / Scroll / Spread / Grid`) |
| 12 | Uncapped `QuickHomeCard` width stretches cards too wide on ultrawide monitors (`1440px+`) | Centered content column `max-width: 1180px` with balanced responsive math down to `1100px` |

---

## 2. Design Tokens — Complete Slint `Theme` Global Specification

> **Color literal format:** Slint uses `#RRGGBBAA` (alpha last). Never use `#AARRGGBB`, CSS `rgba()`, or `@linear-gradient` / `@radial-gradient`.  
> **Contrast guarantee:** Every foreground/background text pair below is mathematically verified to meet or exceed **WCAG 2.1 AA (≥ 4.50:1)** for normal text.

### 2.1 Tonal Surface Elevation (M3E Tiered Hierarchy)

| Slint Token | Role & Usage | Dark Hex | Light Hex |
|---|---|---|---|
| `surface-canvas` | Window backdrop, PDF workspace floor, outer gutter background | `#111113` | `#F1F2F6` |
| `surface-container-low` | Subtle recessed wells, inset inputs, segmented track, quiet footer containers | `#19191C` | `#F6F7FA` |
| `surface-container` | Primary floating islands (Left Drawer, Right Inspector, Recent Island, Home Cards, Modals, Capsules) | `#202024` | `#FFFFFF` |
| `surface-container-high` | Hover state for rows/cards, neutral icon wells, secondary buttons, nested card surfaces, active tab in dark | `#28282E` | `#ECEEF4` |
| `surface-container-highest` | Pressed state, selected neutral chip, active track toggle, combo highlight | `#32323A` | `#E2E5EE` |
| `surface-hero` | Home Hero Welcome Card (flat matte — NO gradient) | `#1B1C22` | `#FFFFFF` |
| `surface-popover` | Floating dropdown menus, Command Palette, Find Bar, Tooltips | `#24242A` | `#FFFFFF` |
| `surface-paper` | Rendered PDF page sheet & thumbnail preview (always true paper) | `#FFFFFF` | `#FFFFFF` |
| `surface-fullscreen` | Presentation mode (`F11` / `Ctrl+L`) backdrop (never harsh `#000000`) | `#0B0B0D` | `#0B0B0D` |
| `scrim` | Backdrop dimming behind modal sheets | `#09090BCC` | `#10152566` |

### 2.2 Hairline Borders (Used Sparingly on Floating Separation Only)

Borders exist solely to define floating edges over matching tonal planes, inputs, and active focus rings — **never** as full-span docked pane dividers.

| Slint Token | Role & Usage | Dark Hex | Light Hex |
|---|---|---|---|
| `border-hairline` | Floating islands, capsules, dropdowns, quiet card edge (~7% white dark) | `#FFFFFF12` | `#E4E6EC` |
| `border-default` | Inputs, secondary/ghost buttons, inactive ring (~8% white dark) | `#FFFFFF14` | `#E4E6EC` |
| `border-strong` | Hovered inputs, hovered neutral cards, elevated popover rim (~12% white dark) | `#FFFFFF1F` | `#CFD3DF` |
| `border-divider` | Ultra-soft internal separators inside menus/sub-panels ONLY (~5% white dark) | `#FFFFFF0D` | `#ECEEF4` |

### 2.3 Brand Accent — Single Calm Tervixa Cobalt

ONE brand accent across the entire app.

| Slint Token | Role & Usage | Dark Hex | Light Hex | Contrast Verified |
|---|---|---|---|---|
| `accent` | Primary filled button, brand mark fill, active toggle fill | `#2E6BFF` | `#1757F4` | White on Dark: **4.50:1** · White on Light: **5.67:1** |
| `accent-hover` | Primary button hover | `#2563EB` | `#1247CC` | White on Dark: **5.17:1** · Light darker than `#1757F4` |
| `accent-pressed` | Primary button pressed | `#2258D9` | `#0E38A3` | — |
| `accent-focus` | Focus ring, active thumbnail border, active tool stroke | `#4D8DFF` | `#1757F4` | — |
| `accent-text` | Links, active tab/nav label, eyebrow tag, mono readout accent | `#6EA3FF` | `#1449CC` | Dark on `#202024`: **6.45:1** · Light on `#FFFFFF`: **7.36:1** |
| `accent-soft` | Tonal pill tint (active tool, active nav, active page, hover well) | `#1A2E52` | `#E4ECFF` | `accent-text` on Dark: **5.36:1** · Light: **6.21:1** |
| `accent-soft-hover` | Hover over an already-active soft pill | `#223A66` | `#D4E1FF` | — |
| `on-accent` | Foreground icon/label inside filled `accent` buttons & brand mark | `#FFFFFF` | `#FFFFFF` | — |

### 2.4 Neutral Icon Wells (Replaces Rainbow Neon Boxes)

| Slint Token | Role & Usage | Dark Hex | Light Hex |
|---|---|---|---|
| `icon-well` | Default icon backing inside Home cards & Left Drawer tool rows | `#28282E` | `#ECEEF4` |
| `icon-well-glyph` | Default icon stroke inside neutral well | `#C8CBD4` | `#3B4154` |
| `icon-well-hover` | Icon backing on card/row hover | `#1A2E52` | `#E4ECFF` |
| `icon-well-glyph-hover` | Icon stroke on card/row hover | `#6EA3FF` | `#1449CC` |

### 2.5 Typography Foreground Hierarchy

| Slint Token | Role & Usage | Dark Hex | Light Hex | Contrast on `surface-container` |
|---|---|---|---|---|
| `text-primary` | Titles, active labels, input text, primary copy | `#F4F5F7` | `#12151C` | Dark: **14.88:1** · Light: **18.26:1** |
| `text-secondary` | Body copy, inactive tab labels, field labels, descriptions | `#B0B3BE` | `#4B5262` | Dark: **7.76:1** · Light: **7.83:1** |
| `text-muted` | Captions, placeholders, metadata, overlines, shortcuts | `#8E92A0` | `#636B7C` | Dark: **5.23:1** (`#28282E`: **4.72:1**) · Light: **5.35:1** (`#ECEEF4`: **4.61:1**) |
| `text-disabled` | Disabled controls (paired with `opacity: 0.45`) | `#6B6F7D` | `#9CA3B2` | Intentional disabled state |

### 2.6 Semantic Status Tokens (Status, Destructive, Security & Audit ONLY)

> **Hard rule:** NEVER use `success`, `warning`, or `danger` to color-code decorative tool tiles or Home category cards. They are reserved exclusively for real destructive buttons (Delete Page, Flatten Form, Apply Redactions), security/signature states, preflight/accessibility audit rows, banners, and toasts.

| Slint Token | Dark Hex | Light Hex | Contrast (`-text` on `-soft`) |
|---|---|---|---|
| `success` | `#34D399` | `#15803D` | — |
| `success-hover` | `#10B981` | `#166534` | — |
| `success-soft` | `#132C22` | `#E6F6EC` | — |
| `success-text` | `#6EE7B7` | `#166534` | Dark: **9.76:1** · Light: **6.37:1** |
| `warning` | `#FBBF24` | `#B45309` | — |
| `warning-soft` | `#2E2410` | `#FDF3E1` | — |
| `warning-text` | `#FCD34D` | `#92400E` | Dark: **10.58:1** · Light: **6.44:1** |
| `danger` | `#DC2626` | `#DC2626` | White on `#DC2626`: **4.83:1** |
| `danger-hover` | `#C81E1E` | `#B91C1C` | White on Dark: **5.74:1** · White on Light: **6.47:1** |
| `danger-pressed` | `#B91C1C` | `#991B1B` | — |
| `danger-soft` | `#33191B` | `#FEECEC` | — |
| `danger-text` | `#FCA5A5` | `#B91C1C` | Dark: **8.54:1** · Light: **5.68:1** |
| `info` / `info-soft` / `info-text` | `#4D8DFF` / `#1A2E52` / `#6EA3FF` | `#1757F4` / `#E4ECFF` / `#1449CC` | Same as accent |

### 2.7 Matte Elevation Shadows & Document Overlays

| Slint Token | Role & Usage | Dark Hex | Light Hex |
|---|---|---|---|
| `shadow-island` | Subtle lift under floating capsules & side islands (`blur: 14px, y: 2px`) | `#00000038` | `#1015250D` |
| `shadow-paper` | Realistic soft matte drop shadow under PDF page sheets (`blur: 28px, y: 8px`) | `#00000066` | `#1015251F` |
| `shadow-popover` | Dropdown menus, Find Bar, Toast (`blur: 24px, y: 8px`) | `#00000073` | `#1015251A` |
| `shadow-modal` | Centered modal sheets (`blur: 40px, y: 12px`) | `#00000099` | `#1015252E` |
| `scrollbar-thumb` | Slim rounded scrollbar thumb (`width: 5px`) | `#FFFFFF24` | `#10152526` |
| `scrollbar-thumb-hover` | Scrollbar thumb hover | `#FFFFFF3D` | `#10152540` |
| `hit-fill` | Passive PDF search match highlight (canvas annotation) | `#FACC1555` | `#FACC1566` |
| `hit-active-fill` | Current PDF search match highlight | `#F59E0B88` | `#F59E0B88` |
| `hit-active-stroke` | Current PDF search match border | `#EA580C` | `#EA580C` |
| `drag-redact-fill` / `stroke` | Live redaction drag preview on PDF page | `#EF444438` / `#EF4444` | `#EF444430` / `#DC2626` |
| `drag-highlight-fill` / `stroke` | Live highlight drag preview on PDF page | `#FACC1555` / `#EAB308` | `#FACC1555` / `#CA8A04` |
| `drag-default-fill` / `stroke` | Live selection/form/shape drag preview on PDF page | `#4D8DFF29` / `#4D8DFF` | `#1757F424` / `#1757F4` |

### 2.8 Copy-Paste-Ready Slint `Theme` Global Skeleton

```slint
export global Theme {
    in-out property <bool> dark-mode: true;

    // Typography families (static TTFs bundled in assets/fonts/)
    out property <string> font-sans: "Inter";
    out property <string> font-mono: "JetBrains Mono";

    // Tiered tonal surfaces (M3E — zero gradients)
    out property <color> surface-canvas: dark-mode ? #111113 : #f1f2f6;
    out property <color> surface-container-low: dark-mode ? #19191c : #f6f7fa;
    out property <color> surface-container: dark-mode ? #202024 : #ffffff;
    out property <color> surface-container-high: dark-mode ? #28282e : #eceef4;
    out property <color> surface-container-highest: dark-mode ? #32323a : #e2e5ee;
    out property <color> surface-hero: dark-mode ? #1b1c22 : #ffffff;
    out property <color> surface-popover: dark-mode ? #24242a : #ffffff;
    out property <color> surface-paper: #ffffff;
    out property <color> surface-fullscreen: #0b0b0d;
    out property <color> scrim: dark-mode ? #09090bcc : #10152566;

    // Restrained hairline borders
    out property <color> border-hairline: dark-mode ? #ffffff12 : #e4e6ec;
    out property <color> border-default: dark-mode ? #ffffff14 : #e4e6ec;
    out property <color> border-strong: dark-mode ? #ffffff1f : #cfd3df;
    out property <color> border-divider: dark-mode ? #ffffff0d : #eceef4;

    // Typography foregrounds (WCAG AA >= 4.5:1 verified)
    out property <color> text-primary: dark-mode ? #f4f5f7 : #12151c;
    out property <color> text-secondary: dark-mode ? #b0b3be : #4b5262;
    out property <color> text-muted: dark-mode ? #8e92a0 : #636b7c;
    out property <color> text-disabled: dark-mode ? #6b6f7d : #9ca3b2;

    // Single calm Tervixa cobalt accent
    out property <color> accent: dark-mode ? #2e6bff : #1757f4;
    out property <color> accent-hover: dark-mode ? #2563eb : #1247cc;
    out property <color> accent-pressed: dark-mode ? #2258d9 : #0e38a3;
    out property <color> accent-focus: dark-mode ? #4d8dff : #1757f4;
    out property <color> accent-text: dark-mode ? #6ea3ff : #1449cc;
    out property <color> accent-soft: dark-mode ? #1a2e52 : #e4ecff;
    out property <color> accent-soft-hover: dark-mode ? #223a66 : #d4e1ff;
    out property <color> on-accent: #ffffff;

    // Neutral icon wells (replaces rainbow icon squares)
    out property <color> icon-well: dark-mode ? #28282e : #eceef4;
    out property <color> icon-well-glyph: dark-mode ? #c8cbd4 : #3b4154;
    out property <color> icon-well-hover: dark-mode ? #1a2e52 : #e4ecff;
    out property <color> icon-well-glyph-hover: dark-mode ? #6ea3ff : #1449cc;

    // Semantic statuses (status/destructive/audit/security ONLY)
    out property <color> success: dark-mode ? #34d399 : #15803d;
    out property <color> success-hover: dark-mode ? #10b981 : #166534;
    out property <color> success-soft: dark-mode ? #132c22 : #e6f6ec;
    out property <color> success-text: dark-mode ? #6ee7b7 : #166534;
    out property <color> warning: dark-mode ? #fbbf24 : #b45309;
    out property <color> warning-soft: dark-mode ? #2e2410 : #fdf3e1;
    out property <color> warning-text: dark-mode ? #fcd34d : #92400e;
    out property <color> danger: #dc2626;
    out property <color> danger-hover: dark-mode ? #c81e1e : #b91c1c;
    out property <color> danger-pressed: dark-mode ? #b91c1c : #991b1b;
    out property <color> danger-soft: dark-mode ? #33191b : #feecec;
    out property <color> danger-text: dark-mode ? #fca5a5 : #b91c1c;
    out property <color> info: dark-mode ? #4d8dff : #1757f4;
    out property <color> info-soft: dark-mode ? #1a2e52 : #e4ecff;
    out property <color> info-text: dark-mode ? #6ea3ff : #1449cc;

    // Matte shadows & scrollbars
    out property <color> shadow-island: dark-mode ? #00000038 : #1015250d;
    out property <color> shadow-paper: dark-mode ? #00000066 : #1015251f;
    out property <color> shadow-popover: dark-mode ? #00000073 : #1015251a;
    out property <color> shadow-modal: dark-mode ? #00000099 : #1015252e;
    out property <color> scrollbar-thumb: dark-mode ? #ffffff24 : #10152526;
    out property <color> scrollbar-thumb-hover: dark-mode ? #ffffff3d : #10152540;

    // Document canvas annotation overlays
    out property <color> hit-fill: dark-mode ? #facc1555 : #facc1566;
    out property <color> hit-active-fill: #f59e0b88;
    out property <color> hit-active-stroke: #ea580c;
    out property <color> drag-redact-fill: dark-mode ? #ef444438 : #ef444430;
    out property <color> drag-redact-stroke: dark-mode ? #ef4444 : #dc2626;
    out property <color> drag-highlight-fill: #facc1555;
    out property <color> drag-highlight-stroke: dark-mode ? #eab308 : #ca8a04;
    out property <color> drag-default-fill: dark-mode ? #4d8dff29 : #1757f424;
    out property <color> drag-default-stroke: dark-mode ? #4d8dff : #1757f4;

    // Spacing & layout tokens (4px grid)
    out property <length> gutter: 10px;
    out property <length> gutter-tight: 8px;
    out property <length> canvas-padding: 32px;
    out property <length> drawer-bottom-pad: 28px;
    out property <length> radius-paper: 6px;
    out property <length> radius-sm: 8px;
    out property <length> radius-md: 12px;
    out property <length> radius-lg: 16px;
    out property <length> radius-xl: 20px;
    out property <length> radius-2xl: 24px;
    out property <length> radius-hero: 28px;

    // Legacy v1.0 aliases (remove once all references migrate)
    out property <color> bg-canvas: root.surface-canvas;
    out property <color> bg-chrome: root.surface-container;
    out property <color> bg-panel: root.surface-container;
    out property <color> bg-card: root.surface-container-high;
    out property <color> bg-card-hover: root.surface-container-highest;
    out property <color> bg-input: root.surface-container-low;
    out property <color> bg-menu: root.surface-popover;
    out property <color> bg-overlay: root.scrim;
    out property <color> border: root.border-default;
    out property <color> border-subtle: root.border-hairline;
}
```

---

## 3. Corner Radius Scale & Concentric Rounding Math

### 3.1 Semantic 4px Grid

| Token | Value | Semantic Assignment |
|---|---|---|
| `radius-paper` | `6px` | **Document exception only:** rendered PDF paper thumbnails & compare sheet inside card containers |
| `radius-sm` | `8px` | Floor for nested UI rectangles (`max(8px, r_outer - padding)`) |
| `radius-md` | `12px` | Inputs (`AfInput`), dropdown triggers (`AfComboBox`), tool drawer rows, bookmark/comment/form/att rows, thumbnail cards, menu items, inline summary cards |
| `radius-lg` | `16px` | Modal inner section containers, sub-panels, grouped input blocks |
| `radius-xl` | `20px` | Floating side islands (Left Drawer, Right Inspector), Recent Documents island, Dropdown menus (`18px`–`20px`) |
| `radius-2xl` | `24px` | Home Hero Welcome Card, Home Recommended Tool Cards, Modal Sheets (`Create`, `Password`, `Prefs`, `About`, `Print`, `Shortcuts`, `Command Palette`) |
| `radius-hero` | `28px` | Optional ceiling for ultra-spacious hero cards at `≥ 1440px` (`24px` default) |
| **Pill / Capsule** | `self.height / 2` (or `self.width / 2` for vertical rails) | Top capsule bar, Command toolbar capsule, Vertical Tool Strip & Right Rail capsules, Bottom status capsule, Find bar capsule, Segmented View pill + segments, Action chips, Primary/Secondary/Ghost/Danger buttons, Search bar, Tab pills, Badges, Toasts, Circular icon wells |

### 3.2 Strict Concentric Math Formula

```text
r_inner = max(8px, r_outer - padding)
```

*Exceptions:*
1. Full pills/circles always use `self.height / 2` (or `self.width / 2` for vertical capsules). When a pill nests inside a capsule with matching padding (`r_outer - padding = inner_height / 2`), concentric perfection holds exactly.
2. PDF paper thumbnail previews use crisp `6px` (`radius-paper`) so paper edges feel architectural rather than cartoonishly blobby.

### 3.3 Concrete Component Concentric Audit

| Outer Container | `r_outer` | Inner `padding` | Formula `max(8, r - p)` | Inner Element | Actual `r_inner` | Status |
|---|---|---|---|---|---|---|
| Top Floating Capsule Bar (`h=48px`) | `24px` | `6px` | `18px` | Menu pills, tabs, search bar, icon btns (`h=36px`) | `18px` (`h/2`) | **Exact (24−6=18)** |
| Command Toolbar Capsule (`h=46px`) | `23px` | `6px` | `17px` | Toolbar buttons, zoom pill, segmented track (`h=34px`) | `17px` (`h/2`) | **Exact (23−6=17)** |
| Segmented View Pill Track (`h=34px`) | `17px` | `3px` | `14px` | Active view segment (`h=28px`) | `14px` (`h/2`) | **Exact (17−3=14)** |
| Left Tool Rail Capsule (`w=48px`) | `24px` | `6px` | `18px` | Tool icon buttons (`36×36px`) | `18px` (`h/2`) | **Exact (24−6=18)** |
| Right Rail Capsule (`w=48px`) | `24px` | `6px` | `18px` | Nav icon buttons (`36×36px`) | `18px` (`h/2`) | **Exact (24−6=18)** |
| Home Hero Card | `24px` | `28px` | `8px` | Pill action chips (`h=40px`) | `20px` (`h/2`) | Pill override |
| Home Recommended Tool Card | `24px` | `20px` | `8px` | Icon well (`40×40px`) | `20px` (`h/2` circle) | Circle pill |
| Home Recent Docs Island | `20px` | `8px` | `12px` | Recent row (`h=56px`) | `12px` | **Exact (20−8=12)** |
| Home Recent Row | `12px` | `10px` (v) / `12px` (h) | `8px` | PDF icon well (`36×36px`) | `8px` (or `18px` circle) | **Exact** |
| Left Drawer Island (`w=276px`) | `20px` | `8px` (scroll body) | `12px` | `ToolRowCard` (`h=52px`) | `12px` | **Exact (20−8=12)** |
| `ToolRowCard` (`h=52px`) | `12px` | `8px` (v) / `10px` (h) | `8px` | Icon well (`34×34px`) | `17px` (circle) or `8px` | **Exact** |
| Right Inspector Island (`w=276px`) | `20px` | `12px` | `8px`→`12px` | Thumbnail Card | `12px` (`8px` grid min; `12px` soft) | Approved |
| Thumbnail Card (inside Right Island) | `12px` | `8px` | `8px` (UI) | PDF Page Preview image | `6px` (`radius-paper`) | Paper exception |
| Organize Grid Page Card | `16px` | `12px` | `8px` | PDF Page Preview image | `6px` (`radius-paper`) | Paper exception |
| Modal Sheet (all 7 modals) | `24px` | `20px` | `8px`→`12px`/`14px` | Inner section / input / list row | `14px` section · `12px` input · pill btn | Approved |
| Command Palette (`580×440`) | `24px` | `12px` | `12px` | Search input (`h=42px`) & cmd rows (`h=38px`) | `21px` search pill · `12px` row | **Exact (24−12=12)** |
| Dropdown Menus | `18px` | `6px` | `12px` | `MenuItemRow` (`h=34px`) | `12px` | **Exact (18−6=12)** |
| Floating Toast (`h=40px`) | `20px` | `6px` | `14px` | Dismiss icon btn (`28×28px`) | `14px` (`h/2`) | **Exact (20−6=14)** |
| Find Bar Capsule (`h=44px`) | `22px` | `6px` | `16px` | Search input & prev/next btns (`h=32px`) | `16px` (`h/2`) | **Exact (22−6=16)** |

---

## 4. Spacing, Floating Gutters & Responsive Breakpoints

### 4.1 Spacing Grid (`4px` base)

`2px` (micro optical nudge only) · `4px` · `6px` (capsule inner pad) · `8px` (tight gutter / row gap) · `10px` (**standard island gutter**) · `12px` (island inner pad / card gap) · `16px` (section gap / modal button gap) · `20px` (card/modal pad) · `24px` (home vertical rhythm) · `28px` (hero pad / **drawer bottom pad**) · `32px` (PDF canvas pad, range `28px–36px`) · `36px` (Home outer viewport pad at `≥1280px`).

### 4.2 Window Size & Breakpoints

- **Preferred launch size:** `1440px × 900px`
- **Design baseline:** `1280px × 820px`
- **Minimum supported size:** `1100px × 720px` (update `MainWindow` `min-width: 1100px; min-height: 720px;` — or graceful fallback down to `960px` only if Right Inspector auto-collapses).

### 4.3 Exact Horizontal Width Budgets

**Workbench Mode (`gutter = 10px`, outer window pad = `10px` left + `10px` right):**

| Viewport Width | Left Drawer | Left Rail | Center PDF Canvas | Right Inspector | Right Rail | Responsive Rule |
|---|---|---|---|---|---|---|
| `1440px` | `276px` | `48px` | **`732px`** | `276px` | `48px` | Full labels on Command Toolbar & Segmented View Pill |
| `1280px` | `276px` | `48px` | **`572px`** | `276px` | `48px` | Full labels on Command Toolbar & Segmented View Pill |
| `1100px` | `244px` | `44px` | **`458px`** | `244px` | `44px` | Compact drawers (`244px`), icon-only View Pill (with tooltips) + icon-only `Fit`/`Width` |
| `< 1080px` (emergency) | `244px` | `44px` | **`≥ 678px`** | *auto-collapsed* | `44px` | Opening Left Drawer below `1080px` collapses Right Inspector so PDF never squishes |

**Home View:**
- Outer `ScrollView` padding: `32px` (at `≥1280px`), `24px` (at `1100px–1279px`).
- Inner content wrapper: `max-width: 1180px`, centered horizontally on wide screens (`1440px+`).
- 4-column card grid gap: `14px`. Exact card width formula: `(content-width - 3 * 14px) / 4` (never hardcode magic `- 108px`!). At `1180px` max → `284.5px` per card; at `1100px` (`pad 24px`) → `252.5px` per card.

**Command Toolbar Capsule Width Budget:**
- At `1280px` (`1260px` capsule width):
  - `All tools` toggle pill (`96px`) + Undo/Redo/RotL/RotR (`140px`) + Page Nav (`208px`) + Zoom `-` `100%` `+` `Fit` `Width` (`234px`) + Segmented View Pill (`276px`) + Spacer (`horizontal-stretch: 1`) + Save pill / Find / Export / Print (`192px`) + gaps/dividers (`≈ 64px`) = **`1210px` ≤ `1260px`**. Zero overflow!
- At `1100px` (`1080px` capsule width):
  - Collapse `Fit` / `Width` / `Save` / View Pill labels to icon-only (`32px` each, tooltips in status bar or hover hint) → saves `≈ 260px`, bringing total to **`≈ 950px` ≤ `1080px`**. Zero overflow!

---

## 5. Typography System (Static Inter + JetBrains Mono)

All static TTF weights are **already present** in `C:\Users\Remya\AcroForge\assets\fonts\`:
- `Inter-Regular.ttf` (400)
- `Inter-Medium.ttf` (500)
- `Inter-SemiBold.ttf` (600)
- `Inter-Bold.ttf` (700)
- `JetBrainsMono-Regular.ttf` (400)
- `JetBrainsMono-Medium.ttf` (500)

> **Never use `font-weight: 800` or `900`.** `Inter-ExtraBold.ttf` is not bundled; all current `font-weight: 800` declarations (`main.slint:403, 595, 2339`) must be changed to `700`.

### 5.1 Type Scale Table

> **Slint 1.19 note:** Slint does **not** support CSS `line-height`. The *Target Leading* column below is achieved optically using container `height` + `vertical-alignment: center` for single lines, and generous `spacing` / padding around multi-line `Text { wrap: word-wrap; }`.

| Style Role | Family | Size | Weight | Target Leading | Letter Spacing | Primary Usage |
|---|---|---|---|---|---|---|
| **Display Hero** | `Inter` | `30px` | `700` | `36px` (`1.20×`) | `-0.5px` | Home Hero `"AcroForge PDF Studio"` |
| **Title** | `Inter` | `20px` | `600` | `26px` (`1.30×`) | `-0.3px` | Modal headers, About app name, Organize Grid header |
| **Section Heading** | `Inter` | `14px` | `600` | `20px` (`1.43×`) | `-0.1px` | Drawer headers (`All tools`, `Pages`, `Bookmarks`), panel sub-headers |
| **Card Title** | `Inter` | `13.5px` | `600` | `19px` (`1.41×`) | `-0.1px` | Home Tool Cards, Recent Doc filenames, Command Palette titles |
| **Body** | `Inter` | `13px` | `400` | `19px` (`1.46×`) | `0px` | Hero subtitle, modal descriptions, comment body, empty states |
| **UI Control** | `Inter` | `12.5px` | `500` | `18px` (`1.44×`) | `0px` | Buttons, menu bar items, doc tabs, toolbar pills, segmented controls, drawer tool titles |
| **Caption / Meta** | `Inter` | `11.5px` | `400` | `16px` (`1.39×`) | `0px` | Tool row descriptions, Home card subtitles, file paths, form hints, status text |
| **Eyebrow / Overline** | `Inter` | `10.5px` | `600` | `14px` (`1.33×`) | `+0.8px` | Section labels (`RECOMMENDED TOOLS`, `RECENT DOCUMENTS`, `CREATE & EDIT`), hero brand eyebrow (`TERVIXA FORGE · TERVIXA.CORP`) |
| **Mono Readout** | `JetBrains Mono` | `11.5px` | `500` | `16px` (`1.39×`) | `0px` | Zoom % (`100%`), page counters (`1 / 1`, `Page 1 of 1`), keyboard shortcuts (`Ctrl+K`, `F1`), PDF version (`PDF 1.7`), file size (`4.8 KB`), page dims, measure readout, hashes/audit codes, COS inspector (`10.5px / 400`) |

### 5.2 Typography Hygiene Rules

1. **Always** set `vertical-alignment: center;` on single-line labels inside fixed-height pills, tabs, menus, buttons, and status items.
2. **Always** add `overflow: elide;` on single-line dynamic text (tab titles, file paths, tool row title & desc, bookmarks, font/image inventory names, attachment names, toast text).
3. **Never** shrink multi-line wrapped copy below `11.5px`.
4. **Never** tighten container height below `font-size + 8px` (minimum `20px` for `11.5px` text, `22px` for `13px` text) so descenders (`g`, `j`, `p`, `q`, `y`) never clip.
5. **Always** use `JetBrains Mono` for numeric readouts that change dynamically (zoom %, page input, page total, cursor XY, distance measure) so widths never jitter horizontally.

---

## 6. Interaction States & Motion Physics

Every interactive control must implement clear tonal state shifts (NO flashy borders, NO neon glows, NO gradients):

| Control Type | Default | Hover | Pressed | Active / Selected | Disabled |
|---|---|---|---|---|---|
| **Primary Pill Button** | `accent` fill, `on-accent` text, no border | `accent-hover` | `accent-pressed` | — | `surface-container-high`, `text-disabled`, `opacity: 0.45` |
| **Secondary / Ghost Pill** | `surface-container-high` fill, `border-default` `1px`, `text-primary` | `surface-container-highest`, `border-strong` | `surface-container-highest` + `border-strong` | `accent-soft` fill, `accent-text`, `border-width: 1px`, `accent-focus` | `opacity: 0.45` |
| **Danger Pill Button** | `danger` fill, `#FFFFFF` text (or soft variant: `danger-soft` fill, `danger-text`) | `danger-hover` | `danger-pressed` | — | `opacity: 0.45` |
| **Icon / Tool / Rail Button** | `transparent`, `text-secondary` glyph | `surface-container-high`, `text-primary` glyph | `surface-container-highest` | `accent-soft` fill, `accent-text` glyph (no heavy border — optional `1px` `accent-focus` at 40% alpha for redact tool only: `danger-soft` + `danger-text`) | `opacity: 0.38` |
| **Card / Tool Row** | `surface-container` (Home) or `transparent`/`surface-container-low` (Drawer), `border-hairline` `1px` (Home) / `0px` (Drawer) | `surface-container-high`, icon well → `icon-well-hover` + `icon-well-glyph-hover`, subtle `border-strong` (Home) | `surface-container-highest` | `accent-soft`, `1.5px` `accent-focus` ring | `opacity: 0.45` |
| **Input (`AfInput`)** | `surface-container-low`, `1px` `border-default`, `text-primary`, placeholder `text-muted` | `border-strong` | — | `1.5px` `accent-focus` border, `surface-container` fill | `opacity: 0.50` |
| **Focus Ring (Keyboard)** | — | — | — | `1.5px` solid `accent-focus` (never Fluent underline, never neon glow) | — |

Transitions: Use subtle Slint property animations (`animate background { duration: 120ms; easing: ease-out; }`, `animate border-color { duration: 120ms; easing: ease-out; }`) on buttons, rows, and tabs. Zero bounce, zero elastic overshoot, zero parallax shimmer.

---

## 7. Component Specifications (1:1 Mapped to AcroForge UI)

### 7.1 `AfLogoMark` & `BrandAvatar` (Top Bar & About Modal)
- **Top Bar AF Mark:** `32×32px`, `border-radius: 10px` (concentric with capsule inner `h=36px`), flat solid `Theme.accent` fill (**NO gradient**), `"AF"` `Inter 12px / 700 / #FFFFFF`.
- **About Modal AF Mark:** `52×52px`, `border-radius: 16px`, flat solid `Theme.accent` fill (**NO gradient**), `"AF"` `Inter 19px / 700 / #FFFFFF`.
- **Top Bar `TF` Avatar:** `32×32px`, `border-radius: 16px` (circle), `Theme.accent-soft` fill, `1px` `Theme.border-hairline`, `"TF"` `Inter 11px / 700 / Theme.accent-text` (calm — avoids competing with primary `Open PDF` / `AF` mark!).

### 7.2 Top Floating Capsule Bar (`h=48px`, `r=24px`)
- Sits `10px` from top, left, and right window edges over `surface-canvas`.
- Fill: `surface-container`, `border: 1px border-hairline`, `drop-shadow` (`shadow-island`, `blur: 14px`, `y: 2px`).
- Inner padding: `6px` all sides; spacing: `4px` between pills.
- Contents (left → right):
  1. `AfLogoMark` (`32×32px`, clickable → Home).
  2. Menu pills (`File`, `Edit`, `View`, `Tools`, `Window`, `Help`): `h=34px`, `r=17px`, `pad-h=12px`, `Inter 12.5px / 500`. Open state → `accent-soft` fill, `accent-text`.
  3. Subtle vertical separator (`1px × 18px`, `border-divider`).
  4. Home pill (`34×34px`, `r=17px`), active → `accent-soft` + `accent-text` icon.
  5. Open document tabs (`horizontal-stretch: 1`, `spacing: 4px`): `h=34px`, `r=17px`, `min-width: 112px`, `max-width: 220px`. Active tab → `surface-container-high` (dark) / `accent-soft` (light) + `1px` `border-hairline` (dark) / transparent (light); dirty dot `6×6px` circle in `accent-focus`; close button `22×22px` circle (`r=11px`).
  6. `+` Open file button (`32×32px`, `r=16px`).
  7. Search tools capsule (`Ctrl+K`): `w=220px` (`168px` at `<1280px`), `h=34px`, `r=17px`, `surface-container-low` fill, `1px border-default`, leading search icon `14px`, `"Search tools..."` `12px text-muted`, trailing `"Ctrl+K"` `JetBrains Mono 10.5px / 500 / text-muted` inside quiet pill (`surface-container-high`, `r=9px`, `pad-h=6px`).
  8. Theme toggle (`34×34px`, `r=17px`, moon/sun `15px`).
  9. `TF` Brand Avatar (`32×32px`, `r=16px`, opens About).

### 7.3 Floating Dropdown Menus (`file`, `edit`, `view`, `tools`, `window`, `help`)
- Drop directly beneath active menu pill with `6px` vertical gap (`y: 64px` from window top).
- `surface-popover`, `r=18px`, `padding: 6px`, `border: 1px border-hairline`, `shadow-popover` (`blur: 24px`, `y: 8px`).
- `MenuItemRow`: `height: 34px`, `r=12px`, hover fill `surface-container-high` (dark/light calm — **NOT** screaming cobalt fill on hover!), text `12.5px / 500 / text-primary`, shortcut `JetBrains Mono 11px / 400 / text-muted`. Separators: `9px` total slot containing `1px` centered `border-divider` inset `10px` from edges.
- Auto-sized height (no clipped `help` menu! Current `main.slint:2189` had `height: 78px` for **4 items** — fix to **`preferred-height`** on all 6 dropdowns!).

### 7.4 Home View Components
Wrapped in centered `ScrollView` (`padding: 32px` at `≥1280px`, `24px` below; inner column `max-width: 1180px`, `spacing: 24px`).

1. **Hero Welcome Card:**
   - **Flat matte tonal surface:** `surface-hero` (`#1B1C22` dark / `#FFFFFF` light), `border-radius: 24px`, `border: 1px border-hairline`, `padding: 28px`, subtle `shadow-island`. **ZERO gradients.**
   - Eyebrow: `"TERVIXA FORGE  ·  TERVIXA.CORP"` — `Inter 10.5px / 600 / +0.8px / accent-text`.
   - Headline: `"AcroForge PDF Studio"` — `Inter 30px / 700 / -0.5px / text-primary`.
   - Subtitle: `Inter 13px / 400 / text-secondary`, `max-width: 680px`, `wrap: word-wrap`.
   - Action row: `HorizontalLayout { alignment: start; spacing: 10px; padding-top: 8px; }` — **hug-content pill chips** (`h=40px`, `r=20px`, `pad-h=20px`, leading `15px` icon):
     - `Open PDF File` — Primary filled (`accent`, `on-accent`).
     - `Create Blank PDF` — Secondary pill (`surface-container-high`, `1px border-default`).
     - `Combine Files` — Secondary pill.
     - `From Images` — Secondary pill.
2. **Recommended Tools (8 cards, 2 rows × 4 columns, `spacing: 14px`):**
   - Section label: `"RECOMMENDED TOOLS"` (`Inter 10.5px / 600 / +0.8px / text-muted`).
   - Card (`QuickHomeCard`): `height: 140px`, `border-radius: 24px`, `padding: 20px`, `spacing: 10px`, `surface-container` fill, `1px border-hairline`.
   - Icon well: **`40×40px` circle (`r=20px`)**, `icon-well` fill, `18px` `icon-well-glyph` (**NO rainbow colors!**). On hover: card → `surface-container-high` + `border-strong`, icon well → `icon-well-hover` + `icon-well-glyph-hover`.
   - Title: `Inter 13.5px / 600 / text-primary`.
   - Subtitle: `Inter 11.5px / 400 / text-muted`, `wrap: word-wrap`.
   - Cards mapped 1:1: `Edit PDF`, `Organize Pages`, `Fill & Sign`, `Protect & Redact`, `Export PDF`, `Compare Files`, `Create from Text`, `Print & Preflight`.
3. **Recent Documents Island:**
   - Section label: `"RECENT DOCUMENTS"` (`Inter 10.5px / 600 / +0.8px / text-muted`).
   - Single grouped island container: `surface-container`, `border-radius: 20px`, `border: 1px border-hairline`, `padding: 8px`, `spacing: 2px`.
   - Row: `height: 56px`, `border-radius: 12px`, `pad-h: 12px`, hover → `surface-container-high`.
   - Leading PDF icon well: `36×36px`, `border-radius: 8px`, `icon-well` fill, `16px` `icon-well-glyph` (hover → `accent-soft` + `accent-text`).
   - Filename: `Inter 13.5px / 600 / text-primary`, `overflow: elide`. Path: `JetBrains Mono` or `Inter` `11.5px / 400 / text-muted`, `overflow: elide`.
   - Trailing action chip: `"Open"` pill (`h=28px, r=14px, pad-h=12px, surface-container-high`, hover → `accent-soft` + `accent-text`).
   - Empty state: centered `height: 76px`, `Inter 12.5px / text-muted`.
4. **Home Footer:** Single quiet centered line (`Inter 11.5px / 400 / text-muted`), `padding-bottom: 12px`.

### 7.5 Workbench Floating Command Toolbar Capsule (`h=46px`, `r=23px`)
- Sits `8px` below Top Capsule Bar, inset `10px` left/right.
- `surface-container`, `border: 1px border-hairline`, `shadow-island`, `padding: 6px`.
- Sub-groups separated by subtle `1px × 18px` `border-divider` pills (NOT full-height dividers):
  1. `All tools` toggle pill (`h=34px, r=17px`): active → `accent-soft` + `accent-text`.
  2. Undo / Redo + Rotate CCW / CW (`32×32px` icon pills).
  3. Page Nav: `|<`, `<`, `AfInput` page box (`w=46px, h=30px, r=10px`, `JetBrains Mono 12px / 500`, centered), `"/ N"` (`JetBrains Mono 11.5px / text-muted`), `>`, `>|`.
  4. Zoom: `-`, zoom readout pill (`w=60px, h=30px, r=15px`, `surface-container-low`, `JetBrains Mono 11.5px / 500`), `+`, `Fit` pill, `Width` pill.
  5. **Segmented View Pill** (M3E signature!): outer track `h=34px, r=17px, pad=3px, surface-container-low, 1px border-hairline`; 4 segments (`Single`, `Scroll`, `Spread`, `Grid`), each `h=28px, r=14px`. Active segment → `accent-soft` fill + `accent-text` (or `surface-container-highest` + `text-primary` in neutral mode — use `accent-soft` + `accent-text` for crisp recognition).
  6. Spacer (`horizontal-stretch: 1`).
  7. Quick actions: `Save` pill (`surface-container-high` or `accent` when `file-modified == true`!), Find (`Ctrl+F`), Export, Print (`34×34px` icon pills).

### 7.6 Conditional Banner & Floating Find Bar (`Ctrl+F`)
- **Banner** (encrypted / signed / redaction status): floating pill strip inset `10px` left/right inside workspace top (`h=34px, r=17px`), semantic `-soft` fill + `-text` label + `24×24px` dismiss circle. Never an edge-to-edge strip.
- **Find Bar:** floats anchored top-center inside the PDF canvas viewport (`y: 12px`, `h=44px, r=22px, pad=6px, surface-popover, 1px border-strong, shadow-popover`). Contains capsule `AfInput` (`w=260px, h=32px, r=16px`), `Aa` toggle pill, Prev/Next pills, `JetBrains Mono` match counter (`find-status`), close circle.

### 7.7 Floating Left Drawer Island (`w=276px` / `244px` compact, `r=20px`)
- Single unified floating card: `surface-container`, `border: 1px border-hairline`, `shadow-island`. **No docked double-bar chrome header** (`bg-chrome` removed!).
- **Drawer Header:** `height: 46px`, transparent on `surface-container`, `pad-h: 14px`, back chevron pill (when in sub-panel), title `Inter 14px / 600 / text-primary`, close icon pill (`28×28px`). Separated from scrollable body ONLY by `1px border-divider` inset `12px` from left/right edges (or `0px` subtle spacer).
- **Scrollable Body (`ScrollView` — CLIPPING FIX, see §9):**
  - `padding-top: 8px; padding-left: 8px; padding-right: 12px; padding-bottom: 28px;`
  - **Catalog View (13 tools across 4 sections):**
    - Section headers (`CREATE & EDIT`, `ORGANIZE & REVIEW`, `FORMS, SIGN & SECURITY`, `PRODUCTION & AUDIT`): `Inter 10.5px / 600 / +0.8px / text-muted`, `padding-top: 10px; padding-left: 8px;`.
    - `ToolRowCard`: `height: 52px`, `border-radius: 12px`, `pad-h: 10px`, `spacing: 10px`, default `transparent` (no harsh card-inside-card boxes!), hover `surface-container-high`.
    - Leading icon well: `34×34px` circle (`r=17px`), `icon-well` fill, `15px` `icon-well-glyph`. On hover → `icon-well-hover` + `icon-well-glyph-hover`. (**Zero rainbow icon boxes!**)
    - Title: `Inter 12.5px / 500 / text-primary`, `overflow: elide`.
    - Description: `Inter 11.5px / 400 / text-muted`, `overflow: elide`.
    - Trailing `24px` quiet spacer / chevron hint on hover.
  - **11 Tool Sub-Panels** (`edit`, `organize`, `comment`, `forms`, `protect`, `export`, `a11y`, `print`, `compare`, `optimize`, `measure`):
    - Use `AfInput`, `AfComboBox`, `AfCheckBox`, pill buttons (`h=34px, r=17px`), and grouped tonal sub-cards (`surface-container-low`, `r=14px`, `padding: 12px`, `spacing: 8px`) instead of stacks of `1px` full-width divider lines!
    - Destructive actions (`Delete Current Page`, `Flatten Form Permanently`, `Search & Redact Term`, `Apply Pending Redactions`) use `danger` or `danger-soft` pill buttons.
    - Readout cards (`compare-summary`, `optimize-summary`, `measure-readout`): `r=12px`, soft tonal fill + matching `1px` semantic border (`measure-readout` uses `JetBrains Mono 14px / 500 / accent-text`).

### 7.8 Slim Floating Vertical Tool Strip Capsule (`w=48px` / `44px` compact, `r=24px`)
- Floats `10px` right of Left Drawer (or left window edge if drawer closed), **vertically hugged or full height minus gutters** (recommended: centered/top-aligned capsule `height: min(parent.height, self.preferred-height)` so it reads unmistakably as a Figma UI3 floating capsule — NOT a docked rail!).
- `surface-container`, `border: 1px border-hairline`, `shadow-island`, `padding: 6px`, `spacing: 3px`.
- 15 tool buttons (`36×36px`, `r=18px`): `select`, `hand`, `highlight`, `underline`, `strikeout`, `note`, `freetext`, `rect`, `ellipse`, `ink`, `stamp`, `link`, `redact`, `measure`, `crop`.
- Active state: `accent-soft` fill + `accent-text` glyph. (`redact` active → `danger-soft` + `danger-text`.)

### 7.9 Airy PDF Canvas Viewport
- Occupies all remaining center space directly over `surface-canvas` (`#111113` dark / `#F1F2F6` light) — **zero borders**, `clip: true`.
- **Reader / Editor Modes (`single`, `continuous`, `two`):**
  - `padding: 32px` (range `28px–36px`) around every page sheet; `spacing: 24px` between stacked pages; `spacing: 20px` between two-page spread sheets.
  - Paper sheet: `surface-paper` (`#FFFFFF`), `border-radius: 2px` (true print paper) or `4px`, `drop-shadow-blur: 28px`, `drop-shadow-color: Theme.shadow-paper`, `drop-shadow-offset-y: 8px`.
  - Search hit boxes & drag previews use `Theme.hit-*` and `Theme.drag-*` tokens.
- **Organize Pages Grid Mode (`organize`):**
  - `padding: 28px`, `spacing: 14px`. Page row cards: `r=16px`, `pad=12px`, `surface-container`, `1px border-hairline`; active → `accent-soft` + `1.5px accent-focus`. Thumbnail paper preview `76×98px`, `r=6px` (`radius-paper`). Action pills `h=30px, r=15px`.
- **Compare Redline View (`compare`):**
  - `padding: 28px`, centered heatmap sheet on `surface-paper` with `shadow-paper`, subtle header pill bar above.

### 7.10 Floating Right Inspector / Pages Island (`w=276px` / `244px` compact, `r=20px`)
- Mirrors Left Drawer Island (`surface-container`, `1px border-hairline`, `shadow-island`).
- Unified header `h=46px`, `pad-h: 14px`, title `Inter 14px / 600`, close pill `28×28px`.
- Scrollable body: `padding: 12px`, `padding-bottom: 28px`, `spacing: 10px`.
- **Tab 0 — `Pages` (Thumbnails):**
  - Card: `border-radius: 12px`, `padding: 10px`, `spacing: 8px`.
  - Inactive: `surface-container-low`, `1px border-hairline`. Hover: `surface-container-high`.
  - **Active (fixed harsh blue box!):** `accent-soft` fill + calm `1.5px accent-focus` ring (NOT `2px` harsh neon!).
  - Inner paper preview: `150×192px` (or scaled proportionally), `surface-paper`, `border-radius: 6px` (`radius-paper`), soft `drop-shadow-blur: 10px`, `shadow-island`.
  - Page label: `JetBrains Mono 11px / 500`, active → `accent-text`, inactive → `text-secondary`.
- **Tab 1 — `Bookmarks`:** `AfInput` + pill `Add`; rows `r=12px, h=36px`, page pill `p.N` in `JetBrains Mono 10.5px / text-muted`.
- **Tab 2 — `Comments`:** Cards `r=12px, pad=12px, surface-container-low`, small `8×8px` annotation color dot (real PDF annotation color — OK!), author `text-muted 11px`, body `text-secondary 12px`.
- **Tab 3 — `Form Fields`:** Cards `r=12px, pad=10px, surface-container-low`, `AfInput` / `AfCheckBox`, semantic `danger` pill `Flatten Form`.
- **Tab 4 — `Attachments`:** Pill `Attach File...`, rows `r=12px, pad=10px`, `size-text` in `JetBrains Mono`.
- **Tab 5 — `Security & Signatures`:** Semantic status card (`r=12px, pad=12px`), `Verify` pill, signature cards (`r=12px`).
- **Tab 6 — `Properties & Assets`:** `AfInput` metadata fields + `Save Metadata` pill; `DOCUMENT STATS`, `FONTS`, `IMAGES`, `LAYERS`, `PDF COS INSPECTOR` all rendered with `JetBrains Mono 11px` aligned key/value rows.
- **Tab 7 — `Audit Findings`:** `A11y` / `Preflight` segmented/pair pills + semantic audit cards (`r=12px, pad=10px`).

### 7.11 Slim Floating Right Navigation Rail Capsule (`w=48px` / `44px` compact, `r=24px`)
- Mirrors Left Tool Strip Capsule (`surface-container`, `1px border-hairline`, `shadow-island`, `padding: 6px`, `spacing: 3px`).
- Height hugs its 8 icon buttons (`8 × 36 + 7 × 3 + 12 = 321px`), top-aligned to match the floating island top edge.
- 8 tabs (`36×36px, r=18px`): Pages, Bookmarks, Comments, Form Fields, Attachments, Security, Properties, Audit.

### 7.12 Calm Bottom Status Capsule / Strip (`h=30px`, `r=15px`)
- Floats `8px` below islands inside `10px` bottom window margin (spans width minus `20px` window insets).
- `surface-container-low`, `1px border-hairline` (very quiet — visually recedes behind islands!).
- Left cluster (all `JetBrains Mono 11px / 500` except tool label):
  - `Page X of Y` (`text-secondary`)
  - `100%` (`text-secondary`)
  - `PDF 1.7` (`text-muted`)
  - `4.8 KB` (`text-muted`)
  - `Tool: select` (`accent-text`, `Inter 11.5px / 500`)
  - `cursor-readout` & `measure-readout` (`JetBrains Mono 11px / accent-text`)
- Right cluster: `status-message` (`Inter 11.5px / 400 / text-secondary`) · `Tervixa Forge` (`Inter 11px / 600 / text-muted`).

### 7.13 Modals, Command Palette & Toast
All modals center inside full-window `Theme.scrim` backdrop:
- Outer sheet: `surface-container`, `border-radius: 24px`, `border: 1px border-hairline`, `shadow-modal` (`blur: 40px, y: 12px`), `padding: 20px` (`28px` on About).
- **Command Palette (`Ctrl+K`):** `580×440px`, `r=24px`, `pad=12px`, top pill search `AfInput` (`h=42px, r=21px`), scrollable rows (`h=38px, r=12px`, hover `surface-container-high`), category badge `text-muted 11px`, shortcut pill `JetBrains Mono 10.5px / accent-text` inside `accent-soft` (`r=8px`).
- **Create Blank PDF:** `420px × preferred-height` (`min 320px`).
- **Password Prompt:** `420px × preferred-height` (`min 230px`).
- **Preferences:** `440px × preferred-height` (`min 290px`). Update `"Dark Mode (Acrobat Pro Charcoal)"` label to `"Dark Mode"` (clean brand voice — no competitor name in UI!).
- **About:** `480px × preferred-height`, solid flat matte `AF` mark (`52×52px, r=16px, accent`).
- **Print PDF:** `440px × preferred-height` (`min 290px`).
- **Keyboard Shortcuts (`F1`):** `480px × preferred-height`; shortcut column `JetBrains Mono 11.5px / 500 / accent-text` in `accent-soft` pill chip (`r=8px, pad-h=8px`).
- **Full-Screen Presentation Pill:** Centered bottom (`y: parent.height - 52px`), `h=36px, r=18px`, `#202024E6` fill, `1px #FFFFFF1F`, `JetBrains Mono` page readout + Esc hint + close circle.
- **Floating Toast:** Centered bottom (`y: parent.height - 84px`), `h=40px, r=20px`, `pad-l=16px, pad-r=8px`, `shadow-popover`. Uses matte semantic `-soft` fill + `-text` label + `1px` semantic border (replaces heavy harsh `#7f1d1d` / `#14532d` dark blocks!).

### 7.14 Custom Matte Tonal Form Controls (Both Dark & Light Safe)

Replace raw Fluent `LineEdit`, `ComboBox`, `CheckBox`, and default scrollbars with reusable components in `crates/ui/src/theme.slint`:

| Component | Spec |
|---|---|
| `AfInput` | `height: 36px` (`42px` palette, `30px` toolbar page box), `border-radius: 12px` (`self.height / 2` in Search/Find), `surface-container-low` fill, `1px border-default` (`1.5px accent-focus` when focused), `Inter 12.5px` (`JetBrains Mono` when `mono: true`). Uses Slint `TextInput` directly (zero Fluent chrome/underline!). Supports `placeholder-text`, `password`, `read-only`, `accepted`, `edited`. |
| `AfComboBox` | `height: 36px`, `border-radius: 12px`, `surface-container-low` fill, `1px border-default`, trailing chevron SVG (`14px`). Opens floating matte popover (`surface-popover`, `r=14px`, `pad=4px`, `shadow-popover`) with `r=10px` hover rows. Zero black-hole Fluent popup! |
| `AfCheckBox` | Custom `18×18px` rounded square (`border-radius: 6px`), unchecked `surface-container-low` + `1.5px border-strong`; checked solid `accent` + crisp white SVG checkmark (`stroke-w: 2.2px`). Label `Inter 12.5px / 400 / text-primary`. Row `height: 28px`, full-row hit target! |
| `AfScrollView` | Custom thin overlay scrollbar (`width: 5px`, `border-radius: 2.5px`, `scrollbar-thumb` / hover `scrollbar-thumb-hover`, inset `3px` from right edge, no harsh track box!). Auto-hides when `content-height <= visible-height`. |

---

## 8. Exact ASCII Layout Blueprints

### 8.1 Home View (`1280×820` — responsive down to `1100×720`)

```text
+-----------------------------------------------------------------------------------------------+  surface-canvas (#111113 / #F1F2F6)
|  10px                                                                                         |
|  +-----------------------------------------------------------------------------------------+  |  Top Floating Capsule Bar (h=48, r=24, pad=6)
|  | [AF] File Edit View Tools Window Help | [H] [showcase.pdf x] [+] ( Q Search... Ctrl+K ) |  |  (o) [TF]
|  +-----------------------------------------------------------------------------------------+  |
|                                                                                               |
|           +-----------------------------------------------------------------------+           |  Centered Wrapper (max-w=1180, pad=32)
|           |  TERVIXA FORGE · TERVIXA.CORP                          r=24, pad=28   |           |  surface-hero (FLAT MATTE — NO GRADIENT)
|           |  AcroForge PDF Studio                           Inter 30px / 700      |           |
|           |  Pure native Rust + Slint PDF workbench — zero WebView...  13px / 400 |           |
|           |  ( Open PDF File )  ( Create Blank )  ( Combine )  ( From Images )    |           |  Hug-content pill chips (h=40, r=20)
|           +-----------------------------------------------------------------------+           |
|                                                                                               |
|           RECOMMENDED TOOLS                                           10.5px / 600 +0.8px     |
|           +-----------------+  +-----------------+  +-----------------+  +-----------------+  |  gap=14px, 4 cols
|           | (o) Edit PDF    |  | (o) Organize    |  | (o) Fill & Sign |  | (o) Protect     |  |  r=24, pad=20, h=140
|           | Add text, wm... |  | Reorder, rot... |  | Forms, sign...  |  | AES-256, red... |  |  Neutral icon wells (40x40, r=20)
|           +-----------------+  +-----------------+  +-----------------+  +-----------------+  |
|           +-----------------+  +-----------------+  +-----------------+  +-----------------+  |
|           | (o) Export PDF  |  | (o) Compare     |  | (o) From Text   |  | (o) Print       |  |  ZERO rainbow neon squares
|           | PNG, DOCX, MD   |  | Diff & heatmap  |  | Text/MD to PDF  |  | Preflight,gray  |  |
|           +-----------------+  +-----------------+  +-----------------+  +-----------------+  |
|                                                                                               |
|           RECENT DOCUMENTS                                            10.5px / 600 +0.8px     |
|           +-----------------------------------------------------------------------+           |  Single Island (r=20, pad=8)
|           | [pdf] showcase.pdf                                           ( Open ) |           |  Row h=56, r=12 (20-8=12 exact)
|           |       C:\...\showcase.pdf                                             |           |
|           | [pdf] ann3.pdf                                               ( Open ) |           |
|           |       C:\...\ann3.pdf                                                 |           |
|           +-----------------------------------------------------------------------+           |
|                                                                                               |
|                    AcroForge v2.0.0 · Tervixa Forge · tervixa.in · Rust + Slint               |
|  +-----------------------------------------------------------------------------------------+  |  Bottom Status Capsule (h=30, r=15)
|  | No document open                                                   Ready   Tervixa Forge|  |
|  +-----------------------------------------------------------------------------------------+  |
+-----------------------------------------------------------------------------------------------+
```

### 8.2 Workbench View (`1280×820` — showing `10px` floating island gutters)

```text
+---------------------------------------------------------------------------------------------------+  surface-canvas
|  +---------------------------------------------------------------------------------------------+  |  Top Capsule (h=48, r=24)
|  | [AF] File Edit View Tools Window Help | [H] [showcase.pdf x] [+] ( Q Search... Ctrl+K ) (o) |  |  [TF]
|  +---------------------------------------------------------------------------------------------+  |
|  8px gap                                                                                          |
|  +---------------------------------------------------------------------------------------------+  |  Command Capsule (h=46, r=23)
|  | ( All tools ) | < > R- R+ | |< < [ 1 ] / 1 > >| | - (100%) + Fit Width | [Single|Scr|Spr|G] |  |  Save Q Dl Pr
|  +---------------------------------------------------------------------------------------------+  |  (Segmented Pill r=17 -> r=14)
|  10px gap                                                                                         |
|  +--------------------+   +--+                                             +-----------------+  +--+
|  | All tools       [x]|10 |o |              32px airy margin               | Pages        [x]|10|o |
|  |--------------------|px |o |   +-------------------------------------+   |-----------------|px|o |
|  | CREATE & EDIT      |   |o |   |                                     |   | +-------------+ |  |o |
|  | (o) Edit PDF       |   |o |   |                                     |   | |  +-------+  | |  |o |
|  | (o) Create Blank   |   |o |   |        Tervixa Report               |   | |  | p.1   |  | |  |o |
|  | (o) Combine Files  |   |o |   |        [ APPROVED ]                 |   | |  |  r=6  |  | |  |o |
|  | (o) Export PDF     |   |o |   |                                     |   | |  +-------+  | |  |o |
|  | ORGANIZE & REVIEW  |   |o |   |          TERVIXA PRO                |   | |   Page 1    | |  |o |
|  | (o) Organize Pages |   |o |   |                                     |   | +-------------+ |  +--+
|  | (o) Comment        |   |o |   |     PDF Paper (#FFFFFF)             |   |  Active: r=12   |  Right Rail
|  | (o) Compare Files  |   |o |   |     Soft matte drop shadow          |   |  accent-soft +  |  w=48, r=24
|  | FORMS & SECURITY   |   |o |   |     (blur=28px, offset-y=8px)       |   |  1.5px ring     |  (hugs 8 icons)
|  | (o) Fill & Sign    |   |o |   |                                     |   |                 |
|  | (o) Protect/Redact |   |o |   +-------------------------------------+   |                 |
|  | PRODUCTION & AUDIT |   |o |              32px airy margin               |                 |
|  | (o) Optimize PDF   |   |o |                                             |                 |
|  | (o) Accessibility  |   |o |                                             |                 |
|  | (o) Print Prod...  |   |o |                                             |                 |
|  | (o) Measure Tools  |   +--+                                             |                 |
|  |   (pad-bot=28px)  ||  Left Rail                                         |  Right Island   |
|  +--------------------+  w=48, r=24                                        |  w=276, r=20    |
|  Left Island w=276,r=20  (15 tools)                                        |  pad=12, r=12   |
|  8px gap                                                                                          |
|  +---------------------------------------------------------------------------------------------+  |  Bottom Status Capsule (h=30, r=15)
|  | Page 1 of 1   100%   PDF 1.7   4.8 KB   Tool: select                  Ready   Tervixa Forge |  |  (JetBrains Mono readouts)
|  +---------------------------------------------------------------------------------------------+  |
+---------------------------------------------------------------------------------------------------+
```

**Responsive `1100×720` Adaptation:**
- Left Drawer & Right Inspector shrink from `276px → 244px`; Vertical Rails shrink from `48px → 44px`.
- Center PDF Canvas stays **`458px`** wide (with `24px` compact padding at `< 1200px`).
- Command Toolbar collapses text labels on `Fit`, `Width`, `Save`, and the 4 Segmented View segments to icon-only pills (`32px` each), keeping the entire capsule well inside `1080px` with zero clipping.
- Search capsule narrows from `220px → 168px`.

---

## 9. Clipping Prevention & Layout Safety Rules

The v1.0 screenshot `acroforge_workbench.png` showed `"Print Production"` vertically clipped at the bottom edge of the Left Drawer. Enforce all 5 rules below to make clipping structurally impossible:

1. **Explicit `ScrollView` content dimensions (mandatory):** Inside both Left Drawer and Right Inspector:
   ```slint
   drawer-scroll := AfScrollView {
       vertical-stretch: 1;
       min-height: 0px;
       content-height: drawer-body.preferred-height;
       content-width: self.visible-width;

       drawer-body := VerticalLayout {
           width: drawer-scroll.visible-width;
           padding-top: 8px;
           padding-left: 8px;
           padding-right: 12px;   // clears 5px scrollbar thumb
           padding-bottom: 28px;  // guarantees final item never kisses edge
           spacing: 6px;
           alignment: start;
           // ... content ...
       }
   }
   ```
2. **Bottom safe padding:** Every vertical `ScrollView` (Home, Left Drawer Catalog, all 11 Tool Panels, Right Inspector Tabs, Command Palette) MUST have `padding-bottom: 28px` (or `16px` inside Command Palette).
3. **Flex shrinkage safety:** Every scrollable pane, inner `VerticalLayout`, and `HorizontalLayout` child carrying elidable text MUST declare `min-width: 0px;` (or `min-height: 0px;` on scroll containers) so Slint never pushes siblings off-screen.
4. **Elide dynamic strings:** Every single-line `Text` in tabs, tool rows, recent paths, bookmarks, attachments, font/image lists, headers, and toasts MUST set `overflow: elide;`.
5. **No hardcoded modal heights that clip content:** Use `preferred-height` + `max-height: root.height - 64px` (with scroll inside if needed), specifically fixing the v1.0 `help` menu bug (`height: 78px` for 4 items!).

---

## 10. Slint 1.19 Implementation Notes

### 10.1 Static TTF Font Imports (Top of `crates/ui/src/main.slint`)

All 6 files already exist in `assets/fonts/` — zero downloads required:

```slint
import "../../../assets/fonts/Inter-Regular.ttf";
import "../../../assets/fonts/Inter-Medium.ttf";
import "../../../assets/fonts/Inter-SemiBold.ttf";
import "../../../assets/fonts/Inter-Bold.ttf";
import "../../../assets/fonts/JetBrainsMono-Regular.ttf";
import "../../../assets/fonts/JetBrainsMono-Medium.ttf";
```

On `MainWindow`:
```slint
default-font-family: "Inter";
default-font-size: 13px;
min-width: 1100px;
min-height: 720px;
background: Theme.surface-canvas;
```

Use `font-family: Theme.font-mono;` explicitly on all mono readouts. Snap all `font-weight: 800` → `700` (since `Inter-ExtraBold.ttf` is not bundled).

### 10.2 `crates/ui/build.rs` & Light Mode "Black-Hole Input" Prevention

Currently `crates/ui/build.rs` hardcodes:
```rust
.with_style("fluent-dark".to_string())
```
That forces all `std-widgets` (`LineEdit`, `ComboBox`, `CheckBox`, `ScrollView`) to stay pitch-dark even when `Theme.dark-mode` is toggled to `false`!

**Required dual protection:**
1. Change `crates/ui/build.rs` to `.with_style("fluent".to_string())`.
2. Sync `Palette.color-scheme` whenever `Theme.dark-mode` changes (via `std-widgets.slint` `Palette` global in `crates/ui/src/lib.rs` on init & inside `toggle_theme()`).
3. Better yet (primary standard for AcroForge v2.0): replace **every** `LineEdit`, `ComboBox`, `CheckBox`, and `ScrollView` in `main.slint` with our custom matte tonal components (`AfInput`, `AfComboBox`, `AfCheckBox`, `AfScrollView` in `theme.slint`). That guarantees **identical Dark and Light rendering**, exact `r=12px` / pill geometry, zero Fluent focus underlines, and zero black-hole controls regardless of OS theme!

### 10.3 Syntax Guardrails for `slint-ui-architect`
- Hex alpha order is **`#RRGGBBAA`** (`#FFFFFF12`, `#1015251F`, `#09090BCC`), **NOT** `#AARRGGBB`.
- Do **NOT** write CSS `line-height` (does not exist in Slint 1.19).
- Always bind `height` / `width` of pill buttons dynamically or strictly so `border-radius: self.height / 2` never distorts.
- Remove unused `badge-color` property from `QuickHomeCard` and `ToolRowCard` completely (prevents accidental rainbow regression!).

---

## 11. Explicit Forbidden Anti-AI-Slop Checklist (QA Gate)

Every PR / redesign build must pass **ALL 16 checks** objectively before shipping. QA should run automated grep checks alongside Dark + Light visual inspection at `1280×820`, `1440×900`, and `1100×720`.

- [ ] **01. Zero gradients:** `Select-String -Path crates/ui/src/*.slint -Pattern "@linear-gradient|@radial-gradient"` returns **0 matches**.
- [ ] **02. Zero rainbow icon squares:** `badge-color` removed from `QuickHomeCard` and `ToolRowCard`; all 8 Home cards and 13 Left Drawer tool rows use `Theme.icon-well` / `Theme.icon-well-glyph` (hover → `accent-soft` / `accent-text`).
- [ ] **03. Zero neon glows / purple accents:** No `#5b2ff0`, `#8b5cf6`, `#ec4899`, `#06b6d4`, or `#0ea5e9` anywhere in UI chrome (`theme.slint` / `main.slint`).
- [ ] **04. Zero wireframe divider soup:** No full-span edge-to-edge `1px` `Rectangle` rules dividing major panes (Top bar, Toolbar, Left Drawer, Tool Rail, Canvas, Right Inspector, Right Rail, Status bar separated exclusively by `8px–10px` `surface-canvas` gutters).
- [ ] **05. Single brand accent enforced:** Only Tervixa cobalt (`#2E6BFF`/`#4D8DFF`/`#6EA3FF` dark, `#1757F4`/`#1449CC` light) used as interactive UI brand accent; semantic red/green/amber appear ONLY on destructive actions, security/signatures, audit findings, banners, and toasts.
- [ ] **06. Zero sharp `5px–8px` outer corners:** No buttons, tabs, cards, inputs, drawers, or modals using `border-radius: 5px`, `6px`, or `7px` (only `radius-paper: 6px` on PDF page preview images, `AfCheckBox` box `6px`, and `2.5px` scrollbar thumb).
- [ ] **07. Concentric math verified:** Top bar (`24-6=18`), Command bar (`23-6=17`), Segmented pill (`17-3=14`), Rails (`24-6=18`), Recent island (`20-8=12`), Drawer rows (`20-8=12`), Dropdowns (`18-6=12`) all match §3.3.
- [ ] **08. No stretched full-width hero buttons:** All 4 Hero action chips hug content (`h=40px, r=20px`, `alignment: start`).
- [ ] **09. Fonts loaded & weights valid:** Static `Inter` + `JetBrains Mono` imported from `assets/fonts/`; `Select-String "font-weight: 800|font-weight: 900"` returns **0 matches**; dynamic numeric readouts use `Theme.font-mono`.
- [ ] **10. Zero clipping in Left Drawer:** At `1280×820` and `1100×720`, scrolling the Left Drawer cleanly displays `"Print Production"` (full descender clearance) AND `"Measure Tools"` with `28px` breathing room beneath.
- [ ] **11. Zero clipping in Dropdowns & Toolbars:** `Help` dropdown displays all 4 items unclipped; Command Toolbar fits completely at `1280×820` (with labels) AND `1100×720` (compact icon mode).
- [ ] **12. Zero harsh `#1757f4` 2px box outlines:** Active `Pages` thumbnail and `Edit PDF` card use calm `accent-soft` fill + subtle `1.5px accent-focus` ring.
- [ ] **13. True Dark & Light Mode parity:** `build.rs` does NOT hardcode `"fluent-dark"`; Light Mode shows zero pitch-black inputs, combo popups, checkboxes, or scrollbars.
- [ ] **14. WCAG AA contrast ≥ 4.5:1:** No token modified below verified §2.5 / §2.3 / §2.6 ratios.
- [ ] **15. Clean brand voice:** Zero competitor references in UI strings (remove `"Acrobat"` from user-facing Preferences checkbox, palette placeholder, and comments).
- [ ] **16. PDF canvas breathing room:** `padding >= 28px` (`32px` default) around PDF sheet with soft matte `shadow-paper` (no flat paper stuck to borders, no heavy black smear).
