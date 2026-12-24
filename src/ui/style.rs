use gtk::gdk;

pub const APP_CSS: &str = r#"
/* ============================================================================
 * Productivity Workspace Design System
 * - Transparent mode: Smoked Obsidian Glass (specular rims + ambient lift)
 * - Solid mode: Braun / Matte Hardware Instrument (machined charcoal plates)
 * - Accent rule: Copper (#F2836B) is reserved strictly for active signal
 * ============================================================================ */

window.pw-window-solid {
    background-color: #0F1316;
    background-image: none;
    color: #EEEDE5;
}

window.pw-window-transparent {
    background-color: transparent;
    background-image: none;
    color: #EEEDE5;
}

window.pw-window-transparent stack,
window.pw-window-transparent scrolledwindow,
window.pw-window-transparent viewport {
    background-color: transparent;
    background-image: none;
}

/* Popovers */
popover.background > contents,
popover > contents {
    background-color: rgba(21, 26, 30, 0.96);
    background-image: none;
    color: #EEEDE5;
    border: 1px solid rgba(255, 255, 255, 0.12);
    border-radius: 10px;
    padding: 6px;
    box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.08),
                0 16px 40px rgba(0, 0, 0, 0.52),
                0 2px 8px rgba(0, 0, 0, 0.32);
}

popover arrow {
    background-color: rgba(21, 26, 30, 0.96);
    border: 1px solid rgba(255, 255, 255, 0.12);
}

popover separator {
    background-color: rgba(255, 255, 255, 0.08);
    min-height: 1px;
    margin: 4px 2px;
}

checkbutton > check {
    background-color: rgba(255, 255, 255, 0.06);
    background-image: none;
    border: 1px solid rgba(255, 255, 255, 0.22);
    border-radius: 4px;
    color: #EEEDE5;
    min-width: 14px;
    min-height: 14px;
}

checkbutton > check:checked {
    background-color: rgba(242, 131, 107, 0.85);
    border-color: #F2836B;
    color: #14171A;
}

/* Top bar — Solid mode full-width docked rail */
.pw-topbar {
    background-color: rgba(18, 22, 26, 0.96);
    background-image: none;
    border-bottom: 1px solid rgba(255, 255, 255, 0.07);
    padding: 5px 12px;
    min-height: 38px;
}

window.pw-window-transparent .pw-topbar {
    background-color: transparent;
    border-bottom: 1px solid transparent;
}

/* Top bar — Transparent mode floating glass capsule */
window.pw-window-transparent .pw-topbar.pw-topbar-pill {
    background-color: rgba(14, 18, 22, 0.84);
    border: 1px solid rgba(255, 255, 255, 0.12);
    border-radius: 999px;
    padding: 4px 8px;
    min-height: 34px;
    box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.11),
                0 12px 32px rgba(0, 0, 0, 0.45),
                0 2px 6px rgba(0, 0, 0, 0.28);
}

.pw-topbar-sep {
    background-color: rgba(255, 255, 255, 0.11);
    min-width: 1px;
    min-height: 16px;
    margin: 4px 2px;
}

.pw-brand-dot {
    min-width: 7px;
    min-height: 7px;
    border-radius: 999px;
    background-color: #F2836B;
    box-shadow: 0 0 8px rgba(242, 131, 107, 0.65);
    margin-right: 2px;
}

.pw-topbar-title {
    font-family: "Adwaita Sans", sans-serif;
    font-size: 13px;
    font-weight: 600;
    letter-spacing: -0.01em;
    color: #EEEDE5;
}

.pw-topbar-btn,
menubutton.pw-topbar-btn > button {
    background-color: transparent;
    background-image: none;
    box-shadow: none;
    border: 1px solid transparent;
    border-radius: 7px;
    padding: 3px 9px;
    color: rgba(238, 237, 229, 0.78);
    font-family: "Adwaita Sans", sans-serif;
    font-size: 12.5px;
    font-weight: 500;
    min-height: 24px;
    transition-property: background-color, border-color, color;
    transition-duration: 140ms;
    transition-timing-function: ease-out;
}

window.pw-window-transparent .pw-topbar.pw-topbar-pill .pw-topbar-btn,
window.pw-window-transparent .pw-topbar.pw-topbar-pill menubutton.pw-topbar-btn > button {
    border-radius: 999px;
    padding: 3px 10px;
}

.pw-topbar-btn label,
menubutton.pw-topbar-btn > button label {
    color: rgba(238, 237, 229, 0.82);
}

.pw-topbar-btn image,
menubutton.pw-topbar-btn > button image {
    color: rgba(238, 237, 229, 0.70);
}

.pw-topbar-btn:hover,
menubutton.pw-topbar-btn > button:hover {
    background-color: rgba(255, 255, 255, 0.10);
    color: #EEEDE5;
}

.pw-topbar-btn:hover label,
menubutton.pw-topbar-btn > button:hover label,
.pw-topbar-btn:hover image,
menubutton.pw-topbar-btn > button:hover image {
    color: #EEEDE5;
}

.pw-topbar-btn:active,
menubutton.pw-topbar-btn > button:active {
    background-color: rgba(255, 255, 255, 0.15);
}

/* Calm frosted active state (copper reserved strictly for live agent signal) */
.pw-topbar-btn:checked,
menubutton.pw-topbar-btn > button:checked,
window.pw-window-transparent .pw-topbar.pw-topbar-pill .pw-topbar-btn:checked,
window.pw-window-transparent .pw-topbar.pw-topbar-pill menubutton.pw-topbar-btn > button:checked {
    background-color: rgba(255, 255, 255, 0.11);
    border-color: rgba(255, 255, 255, 0.08);
    color: #EEEDE5;
}

.pw-topbar-btn:checked label,
menubutton.pw-topbar-btn > button:checked label,
.pw-topbar-btn:checked image,
menubutton.pw-topbar-btn > button:checked image {
    color: #F6F5EF;
}

/* Command palette shortcut hint chip */
.pw-kbd-hint {
    font-family: "JetBrainsMono Nerd Font", "JetBrains Mono", monospace;
    font-size: 9.5px;
    color: rgba(238, 237, 229, 0.56);
    background-color: rgba(255, 255, 255, 0.06);
    border: 1px solid rgba(255, 255, 255, 0.09);
    border-radius: 999px;
    padding: 1px 6px;
}

/* Focus rings */
button:focus-visible,
menubutton > button:focus-visible,
entry:focus-visible,
textview:focus-visible,
row:focus-visible {
    outline: 2px solid rgba(242, 131, 107, 0.85);
    outline-offset: -2px;
}

/* Status pills & badges */
.pw-badge-example {
    font-family: "JetBrainsMono Nerd Font", "JetBrains Mono", monospace;
    font-size: 10.5px;
    color: #F2836B;
    background-color: rgba(242, 131, 107, 0.14);
    border: 1px solid rgba(242, 131, 107, 0.45);
    border-radius: 999px;
    padding: 2px 8px;
}

.pw-badge-error {
    font-family: "JetBrainsMono Nerd Font", "JetBrains Mono", monospace;
    font-size: 10.5px;
    color: #FFD7CE;
    background-color: rgba(196, 62, 52, 0.34);
    border: 1px solid rgba(242, 131, 107, 0.72);
    border-radius: 999px;
    padding: 2px 8px;
}

.pw-fleet-pill {
    background-color: rgba(255, 255, 255, 0.05);
    border: 1px solid rgba(255, 255, 255, 0.09);
    border-radius: 999px;
    padding: 2px 8px;
    min-height: 22px;
}

.pw-fleet-pill.pw-fleet-warn {
    background-color: rgba(227, 168, 87, 0.14);
    border-color: rgba(227, 168, 87, 0.42);
}

.pw-fleet-pill.pw-fleet-quota {
    background-color: rgba(224, 90, 90, 0.16);
    border-color: rgba(224, 90, 90, 0.48);
}

/* Status LED dots */
.pw-led {
    min-width: 7px;
    min-height: 7px;
    border-radius: 999px;
    background-color: #5C676C;
    transition-property: background-color, box-shadow;
    transition-duration: 180ms;
    transition-timing-function: ease-out;
}

.pw-led.pw-led-idle {
    background-color: #5C676C;
}

.pw-led.pw-led-live {
    background-color: #74C68D;
    box-shadow: 0 0 6px rgba(116, 198, 141, 0.65);
}

.pw-led.pw-led-working {
    background-color: #F2836B;
    box-shadow: 0 0 8px rgba(242, 131, 107, 0.85);
}

.pw-led.pw-led-blocked {
    background-color: #E5AA56;
    box-shadow: 0 0 7px rgba(229, 170, 86, 0.72);
}

.pw-led.pw-led-quota {
    background-color: #EB646B;
    box-shadow: 0 0 8px rgba(235, 100, 107, 0.80);
}

.pw-led.pw-led-unconfigured {
    background-color: rgba(154, 166, 170, 0.35);
}

/* ============================================================================
 * Panel Cards (concentric outer 12px -> inner well 8px -> chip/input 6px)
 * ============================================================================ */
.pw-panel-card {
    background-color: #191E22;
    background-image: none;
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 12px;
    color: #EEEDE5;
    box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.06),
                0 10px 26px rgba(0, 0, 0, 0.36),
                0 2px 6px rgba(0, 0, 0, 0.22);
    transition-property: border-color, box-shadow, background-color;
    transition-duration: 150ms;
    transition-timing-function: ease-out;
}

window.pw-window-transparent .pw-panel-card {
    background-color: rgba(14, 18, 22, 0.84);
    border-color: rgba(255, 255, 255, 0.11);
    box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.10),
                0 16px 38px rgba(0, 0, 0, 0.46),
                0 3px 10px rgba(0, 0, 0, 0.28);
}

.pw-panel-card:hover {
    border-color: rgba(255, 255, 255, 0.16);
}

.pw-panel-card.pw-panel-selected {
    border-color: rgba(242, 131, 107, 0.40);
    box-shadow: inset 0 1px 0 rgba(255, 204, 190, 0.12),
                0 18px 42px rgba(0, 0, 0, 0.50);
}

window.pw-window-transparent .pw-panel-card.pw-panel-selected {
    background-color: rgba(15, 19, 24, 0.89);
}

/* Live agent card base rim (CardBeamOverlay paints GPU specular & comet above) */
.pw-panel-card.pw-card-live {
    border-color: rgba(116, 198, 141, 0.24);
}

.pw-panel-card.pw-card-working {
    border-color: rgba(242, 131, 107, 0.20);
}

.pw-panel-card.pw-card-blocked {
    border-color: rgba(229, 170, 86, 0.30);
}

.pw-panel-card.pw-card-quota {
    border-color: rgba(235, 100, 107, 0.36);
}

.pw-panel-card.pw-panel-detached {
    background-color: rgba(20, 25, 29, 0.58);
    border-style: dashed;
    border-color: rgba(255, 255, 255, 0.18);
    box-shadow: none;
}

/* Disable expensive blur shadow & transition churn while actively dragging/resizing */
.pw-panel-card.pw-panel-dragging {
    transition-duration: 0ms;
    box-shadow: inset 0 1px 0 rgba(255, 204, 190, 0.18),
                0 0 0 1px rgba(242, 131, 107, 0.40);
}

/* Panel Header (unified single line with LED + title + seat pill + menu) */
.pw-panel-header {
    min-height: 32px;
    padding: 3px 5px 3px 9px;
    border-bottom: 1px solid rgba(255, 255, 255, 0.065);
}

.pw-panel-title-btn {
    background-color: transparent;
    background-image: none;
    box-shadow: none;
    border: none;
    border-radius: 6px;
    padding: 2px 3px;
    min-height: 22px;
    min-width: 0;
}

.pw-panel-title-btn:hover {
    background-color: rgba(255, 255, 255, 0.05);
}

.pw-panel-sub-btn {
    background-color: transparent;
    background-image: none;
    box-shadow: none;
    border: none;
    border-radius: 999px;
    padding: 0;
    min-height: 20px;
    min-width: 0;
}

.pw-panel-sub-btn:hover {
    background-color: rgba(255, 255, 255, 0.06);
}

.pw-panel-title {
    font-family: "Adwaita Sans", sans-serif;
    font-size: 12px;
    font-weight: 600;
    letter-spacing: -0.01em;
    color: #EEEDE5;
}

.pw-panel-subtitle {
    font-family: "JetBrainsMono Nerd Font", "JetBrains Mono", monospace;
    font-size: 9px;
    color: rgba(238, 237, 229, 0.60);
    padding: 1px 5px;
    border-radius: 999px;
    background-color: rgba(255, 255, 255, 0.055);
    border: 1px solid rgba(255, 255, 255, 0.08);
}

.pw-panel-subtitle.pw-sub-live {
    color: #A8E0B7;
    background-color: rgba(116, 198, 141, 0.12);
    border-color: rgba(116, 198, 141, 0.28);
}

.pw-panel-subtitle.pw-sub-working {
    color: #F79A85;
    background-color: rgba(242, 131, 107, 0.14);
    border-color: rgba(242, 131, 107, 0.34);
}

.pw-panel-subtitle.pw-sub-blocked {
    color: #F0C37C;
    background-color: rgba(229, 170, 86, 0.14);
    border-color: rgba(229, 170, 86, 0.36);
}

.pw-panel-subtitle.pw-sub-quota {
    color: #F4959A;
    background-color: rgba(235, 100, 107, 0.16);
    border-color: rgba(235, 100, 107, 0.38);
}

.pw-panel-menu-btn,
menubutton.pw-panel-menu-btn > button {
    background-color: transparent;
    background-image: none;
    box-shadow: none;
    border: 1px solid transparent;
    border-radius: 6px;
    padding: 0 3px;
    min-height: 22px;
    min-width: 22px;
    color: rgba(238, 237, 229, 0.56);
    transition-property: background-color, color;
    transition-duration: 120ms;
    transition-timing-function: ease-out;
}

menubutton.pw-panel-menu-btn > button image,
menubutton.pw-panel-menu-btn > button label {
    color: rgba(238, 237, 229, 0.58);
}

.pw-panel-menu-btn:hover,
menubutton.pw-panel-menu-btn > button:hover {
    background-color: rgba(255, 255, 255, 0.09);
    color: #EEEDE5;
}

menubutton.pw-panel-menu-btn > button:hover image,
menubutton.pw-panel-menu-btn > button:hover label {
    color: #EEEDE5;
}

.pw-panel-body {
    padding: 7px 9px 5px 9px;
}

.pw-panel-body.pw-panel-body-compact {
    padding: 4px 8px 4px 8px;
}

.pw-panel-card scrollbar {
    background-color: transparent;
    border: none;
}

.pw-panel-card scrollbar slider {
    min-width: 4px;
    min-height: 20px;
    border-radius: 999px;
    background-color: rgba(255, 255, 255, 0.13);
    border: none;
    margin: 2px;
}

.pw-panel-card scrollbar slider:hover {
    background-color: rgba(255, 255, 255, 0.25);
}

.pw-panel-footer {
    border-top: 1px solid rgba(255, 255, 255, 0.06);
    padding: 4px 10px;
    min-height: 26px;
}

.pw-panel-footer.pw-panel-footer-compact {
    padding: 3px 8px;
    min-height: 22px;
}

.pw-panel-footer.pw-panel-footer-compact .pw-link-btn {
    min-height: 18px;
    padding: 1px 5px;
    font-size: 11px;
}

/* Typography */
.pw-hero-name {
    font-family: "Adwaita Sans", sans-serif;
    font-size: 19px;
    font-weight: 650;
    letter-spacing: -0.02em;
    color: #F2F1EA;
}

.pw-body-text {
    font-family: "Adwaita Sans", sans-serif;
    font-size: 13px;
    color: #E7E6DD;
}

.pw-muted-text {
    font-family: "Adwaita Sans", sans-serif;
    font-size: 12px;
    color: rgba(206, 213, 213, 0.72);
}

.pw-mono {
    font-family: "JetBrainsMono Nerd Font", "JetBrains Mono", monospace;
    font-size: 11px;
    font-variant-numeric: tabular-nums;
    color: rgba(202, 210, 210, 0.68);
}

.pw-mono-accent {
    font-family: "JetBrainsMono Nerd Font", "JetBrains Mono", monospace;
    font-size: 11px;
    font-variant-numeric: tabular-nums;
    color: #F48F79;
}

.pw-section-label {
    font-family: "Adwaita Sans", sans-serif;
    font-size: 10px;
    font-weight: 700;
    letter-spacing: 0.06em;
    color: rgba(202, 210, 210, 0.50);
}

/* Subtle footer / inline text buttons */
.pw-link-btn {
    background-color: transparent;
    background-image: none;
    box-shadow: none;
    border: none;
    border-radius: 6px;
    padding: 2px 6px;
    min-height: 20px;
    color: rgba(206, 213, 213, 0.68);
    font-family: "Adwaita Sans", sans-serif;
    font-size: 11.5px;
    font-weight: 500;
    font-variant-numeric: tabular-nums;
    transition-property: background-color, color;
    transition-duration: 120ms;
    transition-timing-function: ease-out;
}

.pw-link-btn label {
    color: rgba(206, 213, 213, 0.72);
}

.pw-link-btn:hover {
    color: #EEEDE5;
    background-color: rgba(255, 255, 255, 0.08);
}

.pw-link-btn:hover label {
    color: #EEEDE5;
}

/* Action buttons */
.pw-action-btn {
    background-color: rgba(255, 255, 255, 0.07);
    background-image: none;
    box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.06);
    border: 1px solid rgba(255, 255, 255, 0.13);
    border-radius: 7px;
    padding: 4px 11px;
    min-height: 26px;
    color: #EEEDE5;
    font-family: "Adwaita Sans", sans-serif;
    font-size: 12px;
    font-weight: 500;
    transition-property: background-color, border-color, color;
    transition-duration: 130ms;
    transition-timing-function: ease-out;
}

.pw-action-btn label {
    color: #EEEDE5;
}

.pw-action-btn:hover {
    border-color: rgba(255, 255, 255, 0.24);
    background-color: rgba(255, 255, 255, 0.12);
}

.pw-action-btn:active {
    background-color: rgba(255, 255, 255, 0.05);
}

.pw-action-btn.pw-primary {
    border-color: rgba(242, 131, 107, 0.65);
    background-color: rgba(242, 131, 107, 0.22);
    color: #FFF4F1;
}

.pw-action-btn.pw-primary label {
    color: #FFF4F1;
}

.pw-action-btn.pw-primary:hover {
    border-color: #F2836B;
    background-color: rgba(242, 131, 107, 0.34);
}

/* List rows (calm left accent instead of loud boxes) */
.pw-row-item {
    background-color: transparent;
    background-image: none;
    box-shadow: none;
    min-height: 21px;
    padding: 3px 7px;
    border-radius: 6px;
    border: none;
    border-left: 2px solid transparent;
    color: #E7E6DD;
    transition-property: background-color, border-color;
    transition-duration: 120ms;
    transition-timing-function: ease-out;
}

.pw-panel-body-compact .pw-row-item {
    min-height: 16px;
    padding: 1px 5px;
}

.pw-panel-body-compact .pw-body-text {
    font-size: 12px;
}

.pw-row-item:hover {
    background-color: rgba(255, 255, 255, 0.06);
}

.pw-row-item.pw-row-selected {
    background-color: rgba(242, 131, 107, 0.095);
    border-left-color: #F2836B;
    border-radius: 2px 6px 6px 2px;
}

.pw-row-icon {
    color: rgba(206, 213, 213, 0.64);
}

.pw-count-badge {
    font-family: "JetBrainsMono Nerd Font", "JetBrains Mono", monospace;
    font-size: 10px;
    font-variant-numeric: tabular-nums;
    color: rgba(206, 213, 213, 0.62);
    background-color: rgba(255, 255, 255, 0.06);
    border-radius: 999px;
    padding: 1px 6px;
}

/* Work log timeline styling */
.pw-log-row {
    background-color: transparent;
    background-image: none;
    box-shadow: none;
    padding: 3px 6px;
    border-radius: 6px;
    border: none;
    border-left: 2px solid transparent;
    transition-property: background-color, border-color;
    transition-duration: 120ms;
    transition-timing-function: ease-out;
}

.pw-panel-body-compact .pw-log-row {
    padding: 2px 5px;
}

.pw-log-row:hover {
    background-color: rgba(255, 255, 255, 0.055);
}

.pw-log-row.pw-row-selected {
    background-color: rgba(242, 131, 107, 0.095);
    border-left-color: #F2836B;
    border-radius: 2px 6px 6px 2px;
}

.pw-log-dot {
    min-width: 6px;
    min-height: 6px;
    border-radius: 999px;
    margin-top: 5px;
    background-color: #7E8C90;
}

.pw-log-dot.pw-actor-leader { background-color: #F2836B; }
.pw-log-dot.pw-actor-main { background-color: #76B3E8; }
.pw-log-dot.pw-actor-desk { background-color: #74C68D; }
.pw-log-dot.pw-actor-bridge { background-color: #E5AA56; }
.pw-log-dot.pw-actor-quota { background-color: #EB646B; }

.pw-log-tag {
    font-family: "JetBrainsMono Nerd Font", "JetBrains Mono", monospace;
    font-size: 9.5px;
    font-weight: 600;
    border-radius: 4px;
    padding: 0 5px;
    color: #E6ECEB;
    background-color: rgba(255, 255, 255, 0.08);
}

.pw-log-tag.pw-tag-quota {
    color: #FFC9CB;
    background-color: rgba(235, 100, 107, 0.24);
}

.pw-log-tag.pw-tag-failover {
    color: #FFE0B0;
    background-color: rgba(229, 170, 86, 0.22);
}

.pw-log-tag.pw-tag-returned {
    color: #C4F0D0;
    background-color: rgba(116, 198, 141, 0.18);
}

.pw-log-tag.pw-tag-assigned {
    color: #FFCEC3;
    background-color: rgba(242, 131, 107, 0.20);
}

/* Pins */
.pw-pin-quote {
    border-left: 2px solid rgba(242, 131, 107, 0.62);
    padding-left: 9px;
}

/* Resize grip — quiet until hovered */
.pw-resize-grip {
    min-width: 16px;
    min-height: 16px;
    margin: 2px;
    color: rgba(238, 237, 229, 0.55);
    opacity: 0.14;
    transition-property: opacity, color;
    transition-duration: 140ms;
    transition-timing-function: ease-out;
}

.pw-panel-card:hover .pw-resize-grip,
.pw-resize-grip:hover {
    opacity: 0.85;
    color: #F2836B;
}

/* Floating bottom wire inspector capsule */
.pw-wire-bar {
    background-color: rgba(18, 22, 26, 0.94);
    background-image: none;
    border: 1px solid rgba(242, 131, 107, 0.36);
    border-radius: 12px;
    margin: 0 14px 10px 14px;
    padding: 6px 12px;
    box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.08),
                0 12px 30px rgba(0, 0, 0, 0.48);
}

/* Preview / Artifact wells */
.pw-preview-header {
    border-bottom: 1px solid rgba(255, 255, 255, 0.06);
    padding-bottom: 4px;
    margin-bottom: 1px;
}

.pw-preview-well {
    background-color: transparent;
    background-image: none;
    border: none;
}

.pw-preview-well textview,
.pw-preview-well textview text {
    background-color: transparent;
    color: #E5E4DC;
}

.pw-preview-image-frame {
    background-color: rgba(8, 10, 13, 0.62);
    background-image: none;
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 7px;
}

.pw-preview-frame {
    background-color: rgba(10, 13, 16, 0.78);
    background-image: none;
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 8px;
}

.pw-preview-frame textview,
.pw-preview-frame textview text {
    background-color: transparent;
    color: #E5E4DC;
}

.pw-drive-pill {
    font-family: "JetBrainsMono Nerd Font", "JetBrains Mono", monospace;
    font-size: 10px;
    color: #F4C983;
    background-color: rgba(229, 170, 86, 0.14);
    border: 1px solid rgba(229, 170, 86, 0.36);
    border-radius: 999px;
    padding: 2px 8px;
}

.pw-text-input {
    background-color: rgba(10, 13, 16, 0.85);
    background-image: none;
    color: #EEEDE5;
    border: 1px solid rgba(255, 255, 255, 0.11);
    border-radius: 7px;
    padding: 5px 9px;
    font-family: "Adwaita Sans", sans-serif;
    font-size: 12.5px;
    transition-property: border-color, background-color;
    transition-duration: 120ms;
    transition-timing-function: ease-out;
}

.pw-text-input:focus-within {
    border-color: rgba(242, 131, 107, 0.65);
}

.pw-banner-kbd {
    background-color: rgba(242, 131, 107, 0.16);
    border: 1px solid rgba(242, 131, 107, 0.55);
    border-radius: 999px;
    padding: 2px 10px;
    font-family: "JetBrainsMono Nerd Font", monospace;
    font-size: 11px;
    color: #FFEAE5;
}

/* ============================================================================
 * Borderless Unified Terminal Well (NO box-inside-box!)
 * ============================================================================ */
.pw-term-bar {
    padding: 2px 0;
}

.pw-leader-layer {
    background-color: transparent;
    border: none;
    border-radius: 0;
    padding: 0;
}

.pw-term-well {
    background-color: rgba(8, 10, 13, 0.86);
    border: 1px solid rgba(255, 255, 255, 0.055);
    border-radius: 8px;
    padding: 1px;
}

.pw-worker-brief {
    font-family: "Adwaita Sans", sans-serif;
    font-size: 10.5px;
    color: rgba(232, 232, 224, 0.82);
    background-color: rgba(255, 255, 255, 0.045);
    border-left: 2px solid rgba(242, 131, 107, 0.55);
    border-radius: 0 5px 5px 0;
    padding: 2px 7px;
}

.pw-worker-brief.pw-brief-returned {
    border-left-color: rgba(116, 198, 141, 0.72);
    background-color: rgba(116, 198, 141, 0.08);
}

button.pw-term-chip.pw-term-chip-active {
    border-color: rgba(242, 131, 107, 0.58);
    background-color: rgba(242, 131, 107, 0.18);
}

button.pw-term-chip.pw-term-chip-active label {
    color: #FFF0EC;
}

button.pw-term-chip {
    background-color: rgba(255, 255, 255, 0.055);
    background-image: none;
    box-shadow: none;
    border: 1px solid rgba(255, 255, 255, 0.09);
    border-radius: 6px;
    padding: 2px 7px;
    min-height: 20px;
    min-width: 0;
    font-family: "JetBrainsMono Nerd Font", "JetBrains Mono", monospace;
    font-size: 10.5px;
    color: rgba(226, 230, 229, 0.78);
    transition-property: background-color, border-color, color;
    transition-duration: 120ms;
    transition-timing-function: ease-out;
}

button.pw-term-chip.pw-term-chip-compact {
    padding: 1px 6px;
    min-height: 18px;
    font-size: 10px;
}

button.pw-term-chip label {
    color: rgba(226, 230, 229, 0.78);
}

button.pw-term-chip:hover {
    border-color: rgba(242, 131, 107, 0.55);
    background-color: rgba(242, 131, 107, 0.16);
}

button.pw-term-chip:hover label {
    color: #FFF2EF;
}

/* Embedded composer bar */
.pw-composer-row {
    background-color: rgba(9, 12, 15, 0.88);
    border: 1px solid rgba(255, 255, 255, 0.09);
    border-radius: 8px;
    padding: 2px 3px 2px 6px;
    transition-property: border-color, background-color;
    transition-duration: 130ms;
    transition-timing-function: ease-out;
}

.pw-composer-row:focus-within {
    border-color: rgba(242, 131, 107, 0.58);
}

entry.pw-chat-entry {
    background-color: transparent;
    background-image: none;
    color: #EEEDE5;
    border: none;
    box-shadow: none;
    padding: 2px 4px;
    min-height: 22px;
    min-width: 0;
    font-family: "Adwaita Sans", sans-serif;
    font-size: 12px;
}

entry.pw-chat-entry.pw-chat-entry-compact {
    padding: 1px 3px;
    min-height: 19px;
    font-size: 11px;
}

entry.pw-chat-entry.pw-chat-entry-compact text {
    min-height: 16px;
}

button.pw-send-icon-btn {
    background-color: rgba(255, 255, 255, 0.10);
    background-image: none;
    border: none;
    border-radius: 6px;
    min-width: 22px;
    min-height: 22px;
    padding: 0;
    color: #EEEDE5;
    transition-property: background-color, color;
    transition-duration: 120ms;
    transition-timing-function: ease-out;
}

button.pw-send-icon-btn:hover {
    background-color: rgba(242, 131, 107, 0.82);
    color: #14171A;
}

button.pw-send-icon-btn:hover image,
button.pw-send-icon-btn:hover label {
    color: #14171A;
}

/* Bridges & Bridger */
.pw-bridge-card {
    background-color: rgba(11, 14, 18, 0.72);
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 8px;
    padding: 7px 9px;
}

.pw-bridge-ready {
    color: #7AD195;
    font-family: "JetBrainsMono Nerd Font", monospace;
    font-size: 10px;
    font-weight: 600;
}

.pw-bridge-fail {
    color: #EB6D75;
    font-family: "JetBrainsMono Nerd Font", monospace;
    font-size: 10px;
}

.pw-bridge-pending {
    color: #E5AA56;
    font-family: "JetBrainsMono Nerd Font", monospace;
    font-size: 10px;
}

button.pw-add-app-btn {
    background-color: rgba(242, 131, 107, 0.16);
    background-image: none;
    border: 1px solid rgba(242, 131, 107, 0.48);
    border-radius: 7px;
    color: #FFF0EC;
    padding: 3px 9px;
    min-height: 24px;
    font-family: "Adwaita Sans", sans-serif;
    font-size: 11.5px;
    font-weight: 500;
}

button.pw-add-app-btn:hover {
    background-color: rgba(242, 131, 107, 0.30);
    border-color: #F2836B;
}

button.pw-bridger-plus-btn {
    background-color: rgba(242, 131, 107, 0.14);
    background-image: none;
    border: 1px solid rgba(242, 131, 107, 0.50);
    border-radius: 12px;
    color: #FFF0EC;
    min-width: 48px;
    min-height: 48px;
    padding: 0;
    font-family: "Adwaita Sans", sans-serif;
    font-size: 22px;
    font-weight: 400;
    transition-property: background-color, border-color, box-shadow;
    transition-duration: 140ms;
    transition-timing-function: ease-out;
}

button.pw-bridger-plus-btn:hover {
    background-color: rgba(242, 131, 107, 0.28);
    border-color: #F2836B;
    box-shadow: 0 0 18px rgba(242, 131, 107, 0.24);
}

button.pw-bridger-plus-btn:disabled {
    background-color: rgba(255, 255, 255, 0.04);
    border-color: rgba(255, 255, 255, 0.10);
    color: rgba(238, 237, 229, 0.30);
}

.pw-bridger-connect-lbl {
    font-family: "Adwaita Sans", sans-serif;
    font-size: 13px;
    font-weight: 600;
    color: #EEEDE5;
}

.pw-bridger-connect-lbl.pw-bridger-locked-lbl {
    color: rgba(206, 213, 213, 0.62);
}

button.pw-bridger-app-row {
    background-color: rgba(12, 16, 20, 0.78);
    background-image: none;
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 8px;
    padding: 8px 10px;
}

button.pw-bridger-app-row:hover {
    background-color: rgba(255, 255, 255, 0.07);
    border-color: rgba(242, 131, 107, 0.48);
}

/* Command Palette (Ctrl+K) */
window.pw-palette-window {
    background-color: rgba(17, 21, 25, 0.96);
    background-image: none;
    color: #EEEDE5;
    border: 1px solid rgba(255, 255, 255, 0.14);
    border-radius: 14px;
    box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.10),
                0 24px 64px rgba(0, 0, 0, 0.65);
}

entry.pw-palette-entry {
    background-color: transparent;
    background-image: none;
    border: none;
    box-shadow: none;
    color: #F4F3EC;
    font-family: "Adwaita Sans", sans-serif;
    font-size: 15px;
    padding: 10px 14px;
    min-height: 40px;
}

.pw-palette-header {
    border-bottom: 1px solid rgba(255, 255, 255, 0.08);
    padding: 4px 10px;
}

.pw-palette-row {
    background-color: transparent;
    background-image: none;
    border: 1px solid transparent;
    border-radius: 8px;
    padding: 7px 10px;
    min-height: 34px;
}

.pw-palette-row:hover {
    background-color: rgba(255, 255, 255, 0.07);
}

.pw-palette-row.pw-palette-selected {
    background-color: rgba(242, 131, 107, 0.16);
    border-color: rgba(242, 131, 107, 0.36);
}

/* ============================================================================
 * App Stage (native desktop app dock viewport + tabbed launcher)
 * ============================================================================ */
.pw-stage-bar {
    padding: 3px 5px;
    border-bottom: 1px solid rgba(255, 255, 255, 0.06);
    background-color: rgba(12, 16, 20, 0.55);
}

.pw-stage-tab {
    background-color: rgba(255, 255, 255, 0.05);
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 6px;
    padding: 0 2px;
}

.pw-stage-tab.pw-stage-tab-active {
    background-color: rgba(242, 131, 107, 0.14);
    border-color: rgba(242, 131, 107, 0.42);
}

button.pw-stage-tab-btn {
    background-color: transparent;
    background-image: none;
    box-shadow: none;
    border: none;
    padding: 1px 5px;
    min-height: 20px;
    min-width: 0;
    font-family: "Adwaita Sans", sans-serif;
    font-size: 11px;
    color: rgba(238, 237, 229, 0.86);
}

button.pw-stage-tab-x {
    background-color: transparent;
    background-image: none;
    box-shadow: none;
    border: none;
    border-radius: 4px;
    padding: 1px 3px;
    min-height: 18px;
    min-width: 18px;
    color: rgba(238, 237, 229, 0.52);
}

button.pw-stage-tab-x:hover {
    background-color: rgba(255, 255, 255, 0.12);
    color: #EEEDE5;
}

button.pw-stage-icon-btn {
    background-color: rgba(255, 255, 255, 0.05);
    background-image: none;
    box-shadow: none;
    border: 1px solid rgba(255, 255, 255, 0.09);
    border-radius: 6px;
    padding: 0;
    min-height: 22px;
    min-width: 22px;
    font-family: "Adwaita Sans", sans-serif;
    font-size: 14px;
    font-weight: 500;
    color: rgba(238, 237, 229, 0.88);
}

button.pw-stage-icon-btn label,
button.pw-stage-icon-btn image {
    color: rgba(238, 237, 229, 0.88);
}

button.pw-stage-icon-btn:hover {
    background-color: rgba(255, 255, 255, 0.11);
    color: #EEEDE5;
}

button.pw-stage-icon-btn.pw-stage-icon-btn-active {
    background-color: rgba(242, 131, 107, 0.16);
    border-color: rgba(242, 131, 107, 0.44);
}

.pw-stage-viewport {
    background-color: rgba(6, 8, 10, 0.86);
    border: none;
    border-radius: 0 0 8px 8px;
}

.pw-stage-home {
    background-color: transparent;
    padding: 8px;
}

.pw-stage-fav-grid flowboxchild {
    padding: 0;
    background-color: transparent;
}

.pw-stage-fav-wrap {
    padding: 0;
}

button.pw-stage-fav-tile {
    background-color: rgba(255, 255, 255, 0.045);
    background-image: none;
    box-shadow: none;
    border: 1px solid rgba(255, 255, 255, 0.075);
    border-radius: 12px;
    padding: 12px 10px 8px 10px;
    min-width: 88px;
    min-height: 88px;
    transition-property: background-color, border-color;
    transition-duration: 120ms;
    transition-timing-function: ease-out;
}

button.pw-stage-fav-tile.pw-stage-fav-tile-compact {
    border-radius: 10px;
    padding: 9px 6px 5px 6px;
    min-width: 68px;
    min-height: 68px;
}

button.pw-stage-fav-tile:hover {
    background-color: rgba(255, 255, 255, 0.095);
    border-color: rgba(242, 131, 107, 0.44);
}

button.pw-stage-fav-tile.pw-stage-fav-tile-running {
    border-color: rgba(114, 214, 168, 0.36);
}

button.pw-stage-fav-tile.pw-stage-fav-add {
    background-color: rgba(255, 255, 255, 0.02);
    border-style: dashed;
    border-color: rgba(255, 255, 255, 0.14);
}

button.pw-stage-fav-tile.pw-stage-fav-add:hover {
    background-color: rgba(255, 255, 255, 0.07);
    border-color: rgba(242, 131, 107, 0.44);
}

.pw-stage-fav-add-icon {
    color: rgba(238, 237, 229, 0.62);
}

.pw-stage-fav-label {
    font-family: "Adwaita Sans", sans-serif;
    font-size: 11px;
    font-weight: 500;
    color: rgba(238, 237, 229, 0.88);
}

.pw-stage-running-dot {
    min-width: 4px;
    min-height: 4px;
    border-radius: 99px;
    background-color: #72D6A8;
}

button.pw-stage-fav-unpin {
    background-color: rgba(16, 20, 24, 0.86);
    background-image: none;
    box-shadow: none;
    border: 1px solid rgba(255, 255, 255, 0.14);
    border-radius: 99px;
    padding: 0;
    min-width: 16px;
    min-height: 16px;
    margin: 3px;
    color: rgba(238, 237, 229, 0.72);
    opacity: 0;
    transition-property: opacity, background-color;
    transition-duration: 110ms;
    transition-timing-function: ease-out;
}

.pw-stage-fav-wrap:hover button.pw-stage-fav-unpin,
button.pw-stage-fav-unpin:focus {
    opacity: 1;
}

button.pw-stage-fav-unpin:hover {
    background-color: rgba(242, 131, 107, 0.34);
    color: #EEEDE5;
}

button.pw-stage-pin-btn {
    background-color: rgba(255, 255, 255, 0.05);
    background-image: none;
    box-shadow: none;
    border: 1px solid rgba(255, 255, 255, 0.10);
    border-radius: 6px;
    padding: 1px 7px;
    min-height: 22px;
    font-family: "Adwaita Sans", sans-serif;
    font-size: 11px;
    color: rgba(238, 237, 229, 0.78);
}

button.pw-stage-pin-btn:hover {
    background-color: rgba(255, 255, 255, 0.11);
    color: #EEEDE5;
}

button.pw-stage-pin-btn.pw-stage-pin-btn-on {
    background-color: rgba(114, 214, 168, 0.14);
    border-color: rgba(114, 214, 168, 0.40);
    color: #8BE4BC;
}

.pw-stage-status {
    background-color: rgba(255, 255, 255, 0.05);
    border: 1px solid rgba(255, 255, 255, 0.09);
    border-radius: 6px;
    padding: 2px 7px;
}

/* ============================================================================
 * Dynamic Workers Board (no terminal clutter on the card; Peek dialog on click)
 * ============================================================================ */
.pw-workers-bar {
    padding: 5px 8px;
    border-bottom: 1px solid rgba(255, 255, 255, 0.06);
    background-color: rgba(12, 16, 20, 0.45);
}

.pw-workers-count {
    font-family: "JetBrains Mono", monospace;
    font-size: 11px;
    color: rgba(238, 237, 229, 0.62);
}

button.pw-workers-auto-pill {
    background-color: rgba(255, 255, 255, 0.05);
    background-image: none;
    box-shadow: none;
    border: 1px solid rgba(255, 255, 255, 0.10);
    border-radius: 99px;
    padding: 1px 8px;
    min-height: 22px;
    font-family: "Adwaita Sans", sans-serif;
    font-size: 11px;
    font-weight: 500;
    color: rgba(238, 237, 229, 0.72);
}

button.pw-workers-auto-pill:hover {
    background-color: rgba(255, 255, 255, 0.10);
    color: #EEEDE5;
}

button.pw-workers-auto-pill.pw-workers-auto-on {
    background-color: rgba(114, 214, 168, 0.16);
    border-color: rgba(114, 214, 168, 0.45);
    color: #8BE4BC;
}

button.pw-workers-add-btn {
    background-color: rgba(242, 131, 107, 0.16);
    background-image: none;
    box-shadow: none;
    border: 1px solid rgba(242, 131, 107, 0.45);
    border-radius: 7px;
    padding: 1px 9px;
    min-height: 22px;
    font-family: "Adwaita Sans", sans-serif;
    font-size: 11px;
    font-weight: 600;
    color: #F4DDD6;
}

button.pw-workers-add-btn:hover {
    background-color: rgba(242, 131, 107, 0.28);
    color: #FFFFFF;
}

.pw-workers-add-row {
    padding: 6px 8px;
    border-bottom: 1px solid rgba(255, 255, 255, 0.06);
    background-color: rgba(20, 24, 29, 0.65);
}

.pw-worker-tile {
    background-color: rgba(255, 255, 255, 0.042);
    border: 1px solid rgba(255, 255, 255, 0.075);
    border-radius: 9px;
    padding: 8px 10px;
}

.pw-worker-tile:hover {
    background-color: rgba(255, 255, 255, 0.065);
    border-color: rgba(255, 255, 255, 0.14);
}

.pw-worker-tile-working {
    border-color: rgba(114, 214, 168, 0.36);
}

.pw-worker-tile-alert {
    border-color: rgba(242, 107, 107, 0.48);
}

.pw-worker-name {
    font-family: "Adwaita Sans", sans-serif;
    font-size: 13px;
    font-weight: 600;
    color: #EEEDE5;
}

.pw-worker-backend {
    font-family: "JetBrains Mono", monospace;
    font-size: 10.5px;
    color: rgba(238, 237, 229, 0.58);
}

.pw-worker-brief {
    font-family: "Adwaita Sans", sans-serif;
    font-size: 11.5px;
    color: rgba(238, 237, 229, 0.80);
}

.pw-worker-done-pill {
    font-family: "JetBrains Mono", monospace;
    font-size: 10px;
    color: #8BE4BC;
    background-color: rgba(114, 214, 168, 0.12);
    border: 1px solid rgba(114, 214, 168, 0.28);
    border-radius: 99px;
    padding: 1px 6px;
}

.pw-worker-status-dot {
    min-width: 7px;
    min-height: 7px;
    border-radius: 99px;
    background-color: rgba(238, 237, 229, 0.36);
}

.pw-worker-dot-pending { background-color: #E6B566; }
.pw-worker-dot-idle { background-color: rgba(238, 237, 229, 0.42); }
.pw-worker-dot-working { background-color: #72D6A8; }
.pw-worker-dot-done { background-color: #5EC9FF; }
.pw-worker-dot-alert { background-color: #F26B6B; }

.pw-worker-task-row {
    background-color: rgba(0, 0, 0, 0.22);
    border-radius: 6px;
    padding: 4px 7px;
}

.pw-worker-peek-view {
    background-color: #0D1116;
    color: #E5E9F0;
    font-family: "JetBrains Mono", monospace;
    font-size: 11.5px;
    padding: 8px;
}

button.pw-worker-mini-btn {
    background-color: rgba(255, 255, 255, 0.05);
    background-image: none;
    box-shadow: none;
    border: 1px solid rgba(255, 255, 255, 0.09);
    border-radius: 5px;
    padding: 1px 6px;
    min-height: 20px;
    font-family: "Adwaita Sans", sans-serif;
    font-size: 10.5px;
    color: rgba(238, 237, 229, 0.78);
}

button.pw-worker-mini-btn:hover {
    background-color: rgba(255, 255, 255, 0.12);
    color: #FFFFFF;
}

/* ============================================================================
 * Leader Card Chrome-Style Top Tabs (merged right into the card's top header)
 * ============================================================================ */
.pw-panel-header.pw-leader-unified-header {
    padding: 3px 5px 0 6px;
    min-height: 32px;
    background-color: rgba(10, 14, 18, 0.34);
    border-bottom: 1px solid rgba(255, 255, 255, 0.08);
}

.pw-leader-tabbar {
    padding: 4px 6px 0 6px;
    background-color: rgba(10, 14, 18, 0.62);
    border-bottom: 1px solid rgba(255, 255, 255, 0.08);
    min-height: 29px;
}

.pw-leader-tabbar.pw-leader-tabbar-inline {
    padding: 0;
    background-color: transparent;
    border-bottom: none;
    min-height: 26px;
}

.pw-leader-tab {
    background-color: rgba(255, 255, 255, 0.04);
    border: 1px solid rgba(255, 255, 255, 0.07);
    border-bottom: none;
    border-radius: 7px 7px 0 0;
    padding: 0 3px 0 4px;
    min-height: 24px;
}

.pw-leader-tab.pw-leader-tab-active {
    background-color: rgba(31, 38, 44, 0.96);
    border-color: rgba(242, 131, 107, 0.44);
    border-bottom: 1px solid rgba(31, 38, 44, 0.96);
}

button.pw-leader-tab-btn {
    background-color: transparent;
    background-image: none;
    box-shadow: none;
    border: none;
    padding: 1px 6px;
    min-height: 22px;
    font-family: "Adwaita Sans", sans-serif;
    font-size: 11px;
    font-weight: 500;
    color: rgba(238, 237, 229, 0.66);
}

button.pw-leader-tab-btn:hover {
    color: #EEEDE5;
}

.pw-leader-tab-active button.pw-leader-tab-btn {
    color: #FFF4EE;
    font-weight: 600;
}

button.pw-leader-plus-btn {
    background-color: transparent;
    background-image: none;
    box-shadow: none;
    border: 1px solid transparent;
    border-radius: 6px;
    min-width: 22px;
    min-height: 22px;
    padding: 0;
    color: rgba(238, 237, 229, 0.72);
    font-size: 13px;
}

button.pw-leader-plus-btn:hover {
    background-color: rgba(255, 255, 255, 0.09);
    color: #FFFFFF;
}

button.pw-boss-stop-btn {
    background-color: rgba(235, 92, 92, 0.22);
    background-image: none;
    box-shadow: none;
    border: 1px solid rgba(235, 92, 92, 0.56);
    border-radius: 99px;
    padding: 1px 8px;
    min-height: 20px;
    font-family: "JetBrains Mono", monospace;
    font-size: 10px;
    font-weight: 600;
    color: #FFD7D7;
}

button.pw-boss-stop-btn:hover {
    background-color: rgba(235, 92, 92, 0.36);
}

.pw-boss-launch-card {
    background-color: rgba(12, 16, 20, 0.58);
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 10px;
    padding: 14px;
}

.pw-boss-status-bar {
    background-color: rgba(12, 16, 20, 0.78);
    border-top: 1px solid rgba(255, 255, 255, 0.07);
    padding: 3px 8px;
    min-height: 24px;
}

.pw-boss-status-warn {
    background-color: rgba(229, 170, 86, 0.14);
    border-top: 1px solid rgba(229, 170, 86, 0.35);
}

.pw-connector-row {
    background-color: rgba(255, 255, 255, 0.032);
    border: 1px solid rgba(255, 255, 255, 0.065);
    border-radius: 8px;
    padding: 6px 9px;
}

.pw-connector-soon-pill {
    font-family: "JetBrains Mono", monospace;
    font-size: 9.5px;
    color: rgba(238, 237, 229, 0.48);
    background-color: rgba(255, 255, 255, 0.05);
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 99px;
    padding: 1px 6px;
}
"#;

pub fn install_app_css() {
    let provider = gtk::CssProvider::new();
    provider.load_from_string(APP_CSS);
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER,
        );
    }
}
