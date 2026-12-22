use gtk4::gdk::Display;
use gtk4::prelude::*;
use gtk4::{CssProvider, STYLE_PROVIDER_PRIORITY_APPLICATION};
use std::sync::Once;

use super::{Presentation, Theme};

struct Palette {
    scope: &'static str,
    frame: &'static str,
    content: &'static str,
    card: &'static str,
    popup: &'static str,
    border: &'static str,
    selected: &'static str,
    accent: &'static str,
    text: &'static str,
    secondary: &'static str,
    action_foreground: &'static str,
    info: &'static str,
    warning: &'static str,
    error: &'static str,
    error_foreground: &'static str,
    success: &'static str,
    focus: &'static str,
    marker: &'static str,
    hover: &'static str,
    active: &'static str,
    border_width: &'static str,
    focus_width: &'static str,
    control_radius: &'static str,
    surface_radius: &'static str,
    outer_radius: &'static str,
    shadow: &'static str,
}

const LIGHT: Palette = Palette {
    scope: ".files-theme-light",
    frame: "#F3F5FB",
    content: "#F8F9FC",
    card: "#FFFFFF",
    popup: "#FFFFFF",
    border: "#D7DCE8",
    selected: "#E8F1FF",
    accent: "#0067C0",
    text: "#1B1B1F",
    secondary: "#5D6470",
    action_foreground: "#FFFFFF",
    info: "#E8F1FF",
    warning: "#FFF4D6",
    error: "#FFEBED",
    error_foreground: "#B3261E",
    success: "#087F5B",
    focus: "#0067C0",
    marker: "#0067C0",
    hover: "alpha(#1B1B1F, 0.06)",
    active: "alpha(#1B1B1F, 0.12)",
    border_width: "1px",
    focus_width: "2px",
    control_radius: "8px",
    surface_radius: "12px",
    outer_radius: "12px",
    shadow: "0 8px 24px rgba(7, 24, 61, 0.14)",
};

const DARK: Palette = Palette {
    scope: ".files-theme-dark",
    frame: "#1C1D20",
    content: "#202124",
    card: "#2B2D31",
    popup: "#2B2D31",
    border: "#4A4D54",
    selected: "#303F52",
    accent: "#8AB4F8",
    text: "#F5F5F5",
    secondary: "#C4C7CC",
    action_foreground: "#14243A",
    info: "#263B54",
    warning: "#4D4024",
    error: "#4E2B2F",
    error_foreground: "#FFB4AB",
    success: "#8BD5B3",
    focus: "#8AB4F8",
    marker: "#8AB4F8",
    hover: "alpha(#F5F5F5, 0.08)",
    active: "alpha(#F5F5F5, 0.14)",
    border_width: "1px",
    focus_width: "2px",
    control_radius: "8px",
    surface_radius: "12px",
    outer_radius: "12px",
    shadow: "0 10px 28px rgba(0, 0, 0, 0.45)",
};

const HIGH_CONTRAST: Palette = Palette {
    scope: ".files-theme-hc",
    frame: "@theme_bg_color",
    content: "@theme_base_color",
    card: "@theme_base_color",
    popup: "@theme_base_color",
    border: "@theme_fg_color",
    selected: "@theme_selected_bg_color",
    accent: "@theme_selected_bg_color",
    text: "@theme_fg_color",
    secondary: "@theme_fg_color",
    action_foreground: "@theme_selected_fg_color",
    info: "@theme_base_color",
    warning: "@theme_base_color",
    error: "@theme_base_color",
    error_foreground: "@theme_fg_color",
    success: "@theme_fg_color",
    focus: "@theme_selected_bg_color",
    marker: "@theme_selected_fg_color",
    hover: "@theme_base_color",
    active: "@theme_bg_color",
    border_width: "2px",
    focus_width: "3px",
    control_radius: "2px",
    surface_radius: "2px",
    outer_radius: "2px",
    shadow: "none",
};

const PALETTES: [&Palette; 3] = [&LIGHT, &DARK, &HIGH_CONTRAST];

const TEMPLATE: &str = r#"
window.files-window__SCOPE__ {
  background-color: __FRAME__;
  color: __TEXT__;
  border: __BORDER_W__ solid __BORDER__;
  border-radius: __R_OUTER__;
}
__SCOPE__ headerbar.files-titlebar {
  min-height: 44px;
  padding: 0 8px;
  margin: 0;
  background-color: __FRAME__;
  background-image: none;
  color: __TEXT__;
  border: none;
  border-bottom: __BORDER_W__ solid __BORDER__;
  border-radius: 0;
  box-shadow: none;
}
__SCOPE__ .files-titlebar windowcontrols {
  margin: 0;
}
__SCOPE__ .files-titlebar windowcontrols button {
  min-width: 48px;
  min-height: 48px;
  padding: 0;
  margin: 0;
  color: __TEXT__;
  background-color: transparent;
  background-image: none;
  border: none;
  border-radius: 0;
  box-shadow: none;
}
__SCOPE__ .files-titlebar windowcontrols button:hover {
  background-color: __HOVER__;
}
__SCOPE__ .files-titlebar windowcontrols button:active {
  background-color: __ACTIVE__;
}
__SCOPE__ .files-titlebar windowcontrols button:focus {
  outline: __FOCUS_W__ solid __FOCUS__;
  outline-offset: -2px;
}
__SCOPE__ .files-titlebar-heading {
  border-radius: 4px;
  padding: 0 4px;
}
__SCOPE__ .files-titlebar-heading:focus {
  outline: __FOCUS_W__ solid __FOCUS__;
  outline-offset: 2px;
}
__SCOPE__ .files-titlebar-title {
  color: __TEXT__;
  font-size: 13px;
  font-weight: 500;
}
__SCOPE__ .files-titlebar-icon {
  color: __ACCENT__;
}
.files-content__SCOPE__ {
  background-color: __FRAME__;
  color: __TEXT__;
}
__SCOPE__ .files-header {
  background-color: __FRAME__;
  padding: 4px 12px 10px 12px;
}
__SCOPE__ .files-header-row {
  margin-bottom: 4px;
}
__SCOPE__ .files-narrow .files-header {
  background-color: __CONTENT__;
  border-top-left-radius: __R_SURFACE__;
  border-top-right-radius: __R_SURFACE__;
  padding: 0 12px 8px 12px;
  margin-top: 4px;
}
__SCOPE__ .files-narrow .files-header-row {
  background-color: __FRAME__;
  margin: 0 -12px 8px -12px;
  padding: 0 12px;
  min-height: 46px;
}
__SCOPE__ .files-header-link .files-control-label {
  color: __ACCENT__;
}
__SCOPE__ .files-header-link .files-control-icon {
  color: __TEXT__;
}
__SCOPE__ .files-page-title {
  font-size: 23px;
  font-weight: 600;
  color: __TEXT__;
}
__SCOPE__ .files-page-subtitle {
  font-size: 13px;
  color: __SECONDARY__;
}
__SCOPE__ .files-navrow {
  background-color: __FRAME__;
  border-bottom: __BORDER_W__ solid __BORDER__;
  padding: 6px 12px;
}
__SCOPE__ .files-pathbar,
__SCOPE__ .files-searchbar {
  padding: 0;
}
__SCOPE__ .files-path-field,
__SCOPE__ .files-search-field {
  background-color: __CARD__;
  border: __BORDER_W__ solid __BORDER__;
  border-radius: __R_CONTROL__;
  min-height: 32px;
  padding: 0 6px;
}
__SCOPE__ .files-search-field {
  min-height: 34px;
}
__SCOPE__ .files-path-field:focus-within,
__SCOPE__ .files-search-field:focus-within {
  outline: __FOCUS_W__ solid __FOCUS__;
  outline-offset: 1px;
}
__SCOPE__ .files-content entry,
__SCOPE__ .files-dialog-body entry {
  min-height: 32px;
  padding: 0 8px;
  border: __BORDER_W__ solid __BORDER__;
  border-radius: __R_CONTROL__;
  background-color: __CARD__;
  background-image: none;
  box-shadow: none;
  color: __TEXT__;
  font-size: 14px;
}
__SCOPE__ .files-content entry:focus,
__SCOPE__ .files-dialog-body entry:focus {
  outline: __FOCUS_W__ solid __FOCUS__;
  outline-offset: 1px;
  border-color: __BORDER__;
  box-shadow: none;
}
__SCOPE__ .files-content .files-path-field entry,
__SCOPE__ .files-content .files-search-field entry {
  min-height: 30px;
  padding: 0 4px;
  border: none;
  border-radius: 0;
  background-color: transparent;
  background-image: none;
  box-shadow: none;
  color: __TEXT__;
  font-size: 14px;
}
__SCOPE__ .files-content .files-path-field entry:focus,
__SCOPE__ .files-content .files-search-field entry:focus {
  outline-width: 0;
  border: none;
  box-shadow: none;
}
__SCOPE__ .files-search-icon {
  color: __SECONDARY__;
}
__SCOPE__ .files-path-sep {
  color: __SECONDARY__;
  font-size: 13px;
}
__SCOPE__ .files-crumb .files-control-label {
  font-size: 14px;
  color: __TEXT__;
}
__SCOPE__ .files-crumb-ancestor .files-control-label {
  color: __ACCENT__;
}
__SCOPE__ .files-crumb-current .files-control-label {
  color: __TEXT__;
}
__SCOPE__ .files-narrow .files-crumb .files-control-label {
  font-size: 15px;
  font-weight: 500;
}
__SCOPE__ .files-narrow .files-navrow {
  background-color: __CARD__;
  border: __BORDER_W__ solid __BORDER__;
  border-radius: __R_SURFACE__;
  margin: 8px 12px 4px 12px;
  padding: 12px 16px;
}
__SCOPE__ .files-narrow .files-path-field {
  background-color: transparent;
  border-color: transparent;
  padding: 0;
}
__SCOPE__ .files-narrow .files-search-field {
  background-color: __CARD__;
  border-color: __BORDER__;
  border-radius: __R_CONTROL__;
  min-height: 32px;
}
__SCOPE__ .files-content .files-narrow .files-path-field entry {
  font-size: 15px;
  font-weight: 500;
}
__SCOPE__ .files-commandbar {
  background-color: __CONTENT__;
  border-bottom: __BORDER_W__ solid __BORDER__;
  border-top-left-radius: __R_SURFACE__;
  border-top-right-radius: __R_SURFACE__;
  padding: 2px 8px;
  min-height: 54px;
}
__SCOPE__ .files-command-button .files-control-visual {
  padding: 6px 4px;
}
__SCOPE__ .files-command-scroller {
  background-color: transparent;
}
__SCOPE__ .files-narrow .files-commandbar {
  border-bottom: none;
  min-height: 48px;
  padding: 2px 12px 0 12px;
}
__SCOPE__ .files-visual-button {
  background-color: transparent;
  background-image: none;
  border: none;
  box-shadow: none;
  padding: 0;
  margin: 0;
  min-width: 48px;
  min-height: 48px;
  color: __TEXT__;
}
__SCOPE__ .files-visual-button:focus {
  outline-width: 0;
  box-shadow: none;
}
__SCOPE__ .files-visual-button:focus .files-control-visual {
  outline: __FOCUS_W__ solid __FOCUS__;
  outline-offset: 2px;
}
__SCOPE__ .files-control-visual {
  background-color: transparent;
  background-image: none;
  border: __BORDER_W__ solid transparent;
  border-radius: __R_CONTROL__;
  padding: 6px 8px;
  min-height: 20px;
  min-width: 20px;
  color: __TEXT__;
}
__SCOPE__ .files-control-label {
  color: __TEXT__;
  font-size: 14px;
}
__SCOPE__ .files-control-icon {
  color: __ACCENT__;
}
__SCOPE__ .files-visual-button:hover .files-control-visual {
  background-color: __HOVER__;
}
__SCOPE__ .files-visual-button:active .files-control-visual {
  background-color: __ACTIVE__;
}
__SCOPE__ .files-surface-button .files-control-visual {
  background-color: __CARD__;
  border-color: __BORDER__;
}
__SCOPE__ .files-surface-button:hover .files-control-visual {
  background-color: __HOVER__;
}
__SCOPE__ .files-surface-button:active .files-control-visual {
  background-color: __ACTIVE__;
}
__SCOPE__ .files-primary-button .files-control-visual {
  background-color: __ACCENT__;
  border-color: __ACCENT__;
  color: __ACTION_FG__;
}
__SCOPE__ .files-primary-button .files-control-label,
__SCOPE__ .files-primary-button .files-control-icon {
  color: __ACTION_FG__;
}
__SCOPE__ .files-primary-button:hover .files-control-visual {
  background-color: __ACCENT__;
  border-color: __ACCENT__;
}
__SCOPE__ .files-primary-button:active .files-control-visual {
  background-color: __ACCENT__;
  border-color: __ACCENT__;
}
__SCOPE__ .files-view-active .files-control-visual {
  background-color: __SELECTED__;
  border-color: __BORDER__;
  box-shadow: inset 0 -3px __MARKER__;
}
__SCOPE__ .files-view-active .files-control-label {
  color: __TEXT__;
}
__SCOPE__ .files-view-active .files-control-icon {
  color: __ACCENT__;
}
__SCOPE__ .files-visual-button:disabled .files-control-label,
__SCOPE__ .files-visual-button:disabled .files-control-icon {
  color: __SECONDARY__;
}
__SCOPE__ .files-surface-button:disabled .files-control-visual,
__SCOPE__ .files-primary-button:disabled .files-control-visual {
  background-color: __CONTENT__;
  background-image: none;
  border-color: __BORDER__;
  box-shadow: none;
}
__SCOPE__ .files-menu-item:disabled .files-control-visual,
__SCOPE__ .files-nav-item:disabled .files-control-visual,
__SCOPE__ .files-bookmark-row:disabled .files-control-visual,
__SCOPE__ .files-crumb:disabled .files-control-visual {
  background-color: transparent;
  border-color: transparent;
  box-shadow: none;
}
__SCOPE__ .files-command-button:disabled .files-control-visual {
  background-color: __CONTENT__;
  border-color: __BORDER__;
  box-shadow: none;
}
__SCOPE__ .files-sidebar {
  background-color: __FRAME__;
  border-right: __BORDER_W__ solid __BORDER__;
  padding: 8px 0;
  min-width: 204px;
}
__SCOPE__ .files-sidebar-title {
  color: __SECONDARY__;
  font-size: 14px;
  font-weight: 600;
  padding: 12px 16px 4px 16px;
}
__SCOPE__ .files-sidebar .files-secondary {
  color: __SECONDARY__;
  padding: 0 16px;
}
__SCOPE__ .files-nav-item,
__SCOPE__ .files-bookmark-row {
  margin: 0 12px;
  border-radius: __R_CONTROL__;
}
__SCOPE__ .files-nav-item .files-control-visual,
__SCOPE__ .files-bookmark-row .files-control-visual {
  padding: 8px 12px 8px 14px;
}
__SCOPE__ .files-current-pill {
  min-width: 3px;
  min-height: 20px;
  border-radius: 2px;
  background-color: __MARKER__;
  margin-right: 4px;
}
__SCOPE__ .files-nav-current .files-control-visual,
__SCOPE__ .files-bookmark-current .files-control-visual {
  background-color: __SELECTED__;
  border-color: __BORDER__;
}
__SCOPE__ .files-nav-current .files-control-label,
__SCOPE__ .files-bookmark-current .files-control-label {
  color: __TEXT__;
}
__SCOPE__ .files-narrow .files-sidebar {
  background-color: __CARD__;
  border: __BORDER_W__ solid __BORDER__;
  border-radius: __R_SURFACE__;
  margin: 8px 12px;
  padding: 8px 0;
  min-width: 0;
}
__SCOPE__ .files-center {
  background-color: __CONTENT__;
  color: __TEXT__;
  padding: 0;
}
__SCOPE__ .files-center scrolledwindow,
__SCOPE__ .files-command-scroller {
  background-color: transparent;
}
__SCOPE__ .files-collection {
  background-color: transparent;
}
__SCOPE__ .files-collection-row {
  min-height: 40px;
  margin: 3px 10px;
  padding: 2px 8px;
  border-radius: __R_CONTROL__;
  background-color: transparent;
  border: __BORDER_W__ solid transparent;
  color: __TEXT__;
}
__SCOPE__ .files-collection-row:hover {
  background-color: __HOVER__;
}
__SCOPE__ .files-row-selected {
  background-color: __SELECTED__;
  border-color: __BORDER__;
}
__SCOPE__ .files-row-selected:hover {
  background-color: __SELECTED__;
}
__SCOPE__ .files-row-focused {
  outline: __FOCUS_W__ solid __FOCUS__;
  outline-offset: 2px;
}
__SCOPE__ .files-list-header {
  color: __SECONDARY__;
  padding: 4px 10px;
}
__SCOPE__ .files-list-header label {
  color: __SECONDARY__;
  font-size: 14px;
}
__SCOPE__ .files-collection-row .files-secondary {
  color: __SECONDARY__;
}
__SCOPE__ .files-row-name {
  font-size: 14px;
  color: __TEXT__;
}
__SCOPE__ .files-row-meta {
  font-size: 13px;
  color: __SECONDARY__;
}
__SCOPE__ .files-selection-mark {
  color: __ACCENT__;
  font-size: 14px;
  font-weight: 600;
}
__SCOPE__ .files-entry-icon {
  color: __ACCENT__;
}
__SCOPE__ .files-icon-folder,
__SCOPE__ .files-icon-image,
__SCOPE__ .files-icon-file {
  color: __ACCENT__;
}
__SCOPE__ .files-narrow .files-collection-row {
  background-color: __CARD__;
  border: __BORDER_W__ solid __BORDER__;
  border-radius: __R_CONTROL__;
  margin: 4px 16px;
  padding: 10px 12px;
  min-height: 60px;
}
__SCOPE__ .files-narrow .files-collection-row:hover {
  background-color: __HOVER__;
}
__SCOPE__ .files-narrow .files-row-selected {
  background-color: __SELECTED__;
  border-color: __BORDER__;
}
__SCOPE__ .files-narrow .files-row-selected:hover {
  background-color: __SELECTED__;
}
__SCOPE__ .files-narrow .files-row-name {
  font-size: 15px;
  font-weight: 500;
}
__SCOPE__ .files-narrow .files-row-meta {
  font-size: 13px;
  color: __SECONDARY__;
}
__SCOPE__ .files-narrow .files-row-action {
  margin-top: 2px;
}
__SCOPE__ .files-narrow .files-row-action .files-control-visual {
  min-height: 32px;
  padding: 0 8px;
}
__SCOPE__ .files-row-action .files-control-visual {
  background-color: __CARD__;
  border-color: __BORDER__;
  border-radius: __R_CONTROL__;
}
__SCOPE__ .files-grid-item {
  min-width: 160px;
  min-height: 180px;
  padding: 10px 8px;
  border-radius: __R_CONTROL__;
  background-color: transparent;
  border: __BORDER_W__ solid transparent;
  color: __TEXT__;
}
__SCOPE__ .files-grid-item:hover {
  background-color: __HOVER__;
}
__SCOPE__ .files-grid-selected {
  background-color: __SELECTED__;
  border-color: __BORDER__;
}
__SCOPE__ .files-grid-selected:hover {
  background-color: __SELECTED__;
}
__SCOPE__ .files-grid-focused {
  outline: __FOCUS_W__ solid __FOCUS__;
  outline-offset: 2px;
}
__SCOPE__ .files-grid-name {
  font-size: 14px;
  color: __TEXT__;
}
__SCOPE__ .files-grid-visual {
  margin: 2px 0;
}
__SCOPE__ .files-grid-mark {
  min-width: 16px;
  min-height: 16px;
}
__SCOPE__ .files-properties {
  background-color: __CARD__;
  border: __BORDER_W__ solid __BORDER__;
  border-radius: __R_SURFACE__;
  padding: 12px 16px;
  min-width: 264px;
  margin: 9px 8px 9px 0;
}
__SCOPE__ .files-narrow .files-properties {
  min-width: 0;
  margin: 8px 12px;
}
__SCOPE__ .files-properties-title {
  font-weight: 600;
  font-size: 20px;
  color: __TEXT__;
}
__SCOPE__ .files-properties-preview {
  min-height: 140px;
  padding: 0;
  border: none;
  border-radius: 0;
  background-color: transparent;
}
__SCOPE__ .files-narrow .files-properties-preview {
  min-height: 100px;
}
__SCOPE__ .files-properties-name {
  font-size: 14px;
  font-weight: 600;
  color: __TEXT__;
}
__SCOPE__ .files-properties-sub {
  font-size: 14px;
  color: __SECONDARY__;
}
__SCOPE__ .files-property-row {
  padding: 2px 0;
}
__SCOPE__ .files-property-label {
  color: __SECONDARY__;
  font-size: 13px;
  min-width: 76px;
}
__SCOPE__ .files-property-value {
  font-size: 14px;
  color: __SECONDARY__;
}
__SCOPE__ .files-statusbar {
  background-color: __CONTENT__;
  color: __SECONDARY__;
  border-top: __BORDER_W__ solid __BORDER__;
  padding: 8px 16px;
  font-size: 13px;
}
__SCOPE__ .files-statusbar label {
  color: __SECONDARY__;
  font-size: 13px;
}
__SCOPE__ .files-selected-count {
  font-weight: 400;
  color: __SECONDARY__;
}
__SCOPE__ .files-secondary {
  color: __SECONDARY__;
  font-size: 13px;
}
__SCOPE__ .files-pane-title {
  font-weight: 600;
  font-size: 14px;
  color: __TEXT__;
}
__SCOPE__ .files-error-text {
  color: __ERROR_FG__;
}
__SCOPE__ .files-warning-text {
  color: __TEXT__;
}
__SCOPE__ .files-success-text {
  color: __SUCCESS__;
}
__SCOPE__ .files-empty-title {
  font-size: 14px;
  font-weight: 500;
  color: __TEXT__;
}
__SCOPE__ .files-state-card {
  background-color: __CARD__;
  border: __BORDER_W__ solid __BORDER__;
  border-radius: __R_CONTROL__;
  padding: 6px 12px;
  min-height: 60px;
}
__SCOPE__ .files-state-card-warning {
  background-color: __WARNING__;
}
__SCOPE__ .files-state-card-error {
  background-color: __ERROR__;
}
__SCOPE__ .files-state-card-info {
  background-color: __INFO__;
}
__SCOPE__ .files-state-title {
  font-size: 14px;
  font-weight: 500;
  color: __TEXT__;
}
__SCOPE__ .files-state-detail {
  font-size: 13px;
  color: __SECONDARY__;
}
__SCOPE__ .files-state-card-error .files-state-title,
__SCOPE__ .files-state-card-error .files-state-icon {
  color: __ERROR_FG__;
}
__SCOPE__ .files-state-icon {
  color: __TEXT__;
}
__SCOPE__ .files-focus-ring:focus {
  outline: __FOCUS_W__ solid __FOCUS__;
  outline-offset: 2px;
}
__SCOPE__ .files-badge {
  font-size: 12px;
  padding: 2px 8px;
  border-radius: 10px;
  background-color: __INFO__;
  color: __TEXT__;
  border: __BORDER_W__ solid __BORDER__;
}
popover.files-popover__SCOPE__ > contents {
  background-color: __POPUP__;
  color: __TEXT__;
  border: __BORDER_W__ solid __BORDER__;
  border-radius: __R_SURFACE__;
  padding: 6px;
  box-shadow: __SHADOW__;
}
popover.files-popover__SCOPE__ > arrow {
  background-color: __POPUP__;
  border: __BORDER_W__ solid __BORDER__;
}
__SCOPE__ .files-menu-title {
  font-size: 14px;
  font-weight: 600;
  color: __SECONDARY__;
  padding: 6px 8px;
}
__SCOPE__ .files-menu-separator {
  min-height: 1px;
  background-color: __BORDER__;
  margin: 4px 0;
}
__SCOPE__ .files-menu-item {
  min-height: 48px;
  border-radius: __R_CONTROL__;
}
__SCOPE__ .files-menu-item .files-control-visual {
  background-color: transparent;
  border-color: transparent;
  border-radius: __R_CONTROL__;
  padding: 8px 10px;
}
__SCOPE__ .files-menu-item:hover .files-control-visual {
  background-color: __HOVER__;
}
__SCOPE__ .files-menu-item:active .files-control-visual {
  background-color: __ACTIVE__;
}
__SCOPE__ .files-menu-item:disabled .files-control-visual {
  background-color: transparent;
  border-color: transparent;
}
__SCOPE__ .files-banner-info,
__SCOPE__ .files-banner-warning,
__SCOPE__ .files-banner-error,
__SCOPE__ .files-banner-success,
__SCOPE__ .files-banner-neutral {
  background-color: __CARD__;
  border: __BORDER_W__ solid __BORDER__;
  border-radius: __R_CONTROL__;
  padding: 10px 12px;
  margin: 6px 12px 0 12px;
  color: __TEXT__;
}
__SCOPE__ .files-banner-info {
  background-color: __INFO__;
}
__SCOPE__ .files-banner-warning {
  background-color: __WARNING__;
}
__SCOPE__ .files-banner-error {
  background-color: __ERROR__;
}
__SCOPE__ .files-banner-success {
  background-color: __CARD__;
}
__SCOPE__ .files-banner-neutral {
  background-color: __CARD__;
}
__SCOPE__ .files-banner-info .files-pane-title,
__SCOPE__ .files-banner-warning .files-pane-title,
__SCOPE__ .files-banner-neutral .files-pane-title {
  color: __TEXT__;
}
__SCOPE__ .files-banner-error .files-pane-title,
__SCOPE__ .files-banner-error .files-feedback-icon {
  color: __ERROR_FG__;
}
__SCOPE__ .files-banner-success .files-pane-title,
__SCOPE__ .files-banner-success .files-feedback-icon {
  color: __SUCCESS__;
}
__SCOPE__ .files-banner-neutral .files-feedback-icon {
  color: __ACCENT__;
}
__SCOPE__ .files-feedback-icon {
  color: __TEXT__;
}
__SCOPE__ .files-banner-info .files-secondary,
__SCOPE__ .files-banner-warning .files-secondary,
__SCOPE__ .files-banner-error .files-secondary,
__SCOPE__ .files-banner-success .files-secondary,
__SCOPE__ .files-banner-neutral .files-secondary {
  color: __SECONDARY__;
}
__SCOPE__ .files-handoff-title {
  font-size: 19px;
  font-weight: 600;
  color: __TEXT__;
}
__SCOPE__ .files-handoff-detail {
  font-size: 14px;
  color: __TEXT__;
}
__SCOPE__ .files-handoff-target {
  font-size: 13px;
  color: __SECONDARY__;
}
__SCOPE__ .files-banner-error .files-handoff-title {
  color: __ERROR_FG__;
}
__SCOPE__ .files-banner-success .files-handoff-title {
  color: __SUCCESS__;
}
__SCOPE__ .files-surface {
  background-color: __CARD__;
  border: __BORDER_W__ solid __BORDER__;
  border-radius: __R_SURFACE__;
}
__SCOPE__ .files-jobs-panel {
  background-color: __CARD__;
  border: __BORDER_W__ solid __BORDER__;
  border-radius: __R_SURFACE__;
  padding: 12px 16px;
  margin: 8px 12px;
}
__SCOPE__ .files-job-title {
  font-size: 20px;
  font-weight: 600;
  color: __TEXT__;
}
__SCOPE__ .files-job-summary {
  font-size: 14px;
  color: __TEXT__;
}
__SCOPE__ .files-job-card {
  background-color: transparent;
  border: none;
  padding: 4px 0;
}
__SCOPE__ .files-job-progress trough {
  min-height: 4px;
  min-width: 4px;
  padding: 0;
  margin: 0;
  border: none;
  border-radius: 2px;
  background-color: __BORDER__;
}
__SCOPE__ .files-job-progress progress {
  min-height: 4px;
  min-width: 0;
  padding: 0;
  margin: 0;
  border: none;
  border-radius: 2px;
  background-color: __ACCENT__;
}
__SCOPE__ .files-job-item-name {
  font-size: 14px;
  color: __TEXT__;
}
__SCOPE__ .files-job-item-state {
  font-size: 14px;
  color: __SECONDARY__;
}
__SCOPE__ .files-job-item-state.files-success-text {
  color: __SUCCESS__;
}
__SCOPE__ .files-job-item-state.files-error-text {
  color: __ERROR_FG__;
}
window.files-dialog-window__SCOPE__ {
  background-color: __CARD__;
  color: __TEXT__;
  border: __BORDER_W__ solid __BORDER__;
  border-radius: __R_SURFACE__;
  box-shadow: __SHADOW__;
}
__SCOPE__ .files-dialog-body {
  background-color: __CARD__;
  padding: 20px;
}
__SCOPE__ .files-dialog-body label {
  color: __TEXT__;
}
__SCOPE__ .files-dialog-title {
  font-size: 20px;
  font-weight: 600;
  color: __TEXT__;
}
__SCOPE__ .files-dialog-body .files-secondary {
  color: __SECONDARY__;
}
__SCOPE__ .files-dialog-error {
  background-color: __ERROR__;
  border: __BORDER_W__ solid __BORDER__;
  border-radius: __R_CONTROL__;
  padding: 10px 12px;
}
__SCOPE__ .files-dialog-error .files-state-icon {
  color: __ERROR_FG__;
}
__SCOPE__ .files-dialog-error label {
  color: __SECONDARY__;
}
__SCOPE__ .files-dialog-error .files-error-title {
  color: __ERROR_FG__;
  font-size: 14px;
  font-weight: 500;
}
__SCOPE__ .files-dialog-actions {
  padding-top: 4px;
}
__SCOPE__ .files-button-reason {
  font-size: 12px;
  color: __SECONDARY__;
  padding: 0 2px;
}
__SCOPE__ .files-conflict-path {
  font-size: 14px;
  color: __TEXT__;
}
__SCOPE__ .files-network-card {
  background-color: __CARD__;
  border: __BORDER_W__ solid __BORDER__;
  border-radius: __R_SURFACE__;
  padding: 12px 16px;
}
__SCOPE__ .files-drop-summary {
  background-color: __CARD__;
  border: __BORDER_W__ solid __BORDER__;
  border-radius: __R_SURFACE__;
  padding: 10px 12px;
}
__SCOPE__ .files-drop-title {
  font-size: 15px;
  font-weight: 600;
  color: __TEXT__;
}
"#;

const BASE_CSS: &str = r#"
window.files-dialog-window.files-no-shadow,
window.files-window.files-no-shadow,
popover.files-popover.files-no-shadow > contents {
  box-shadow: none;
}
window.files-square-frame.files-window,
window.files-square-frame.files-dialog-window {
  border-radius: 0;
}
window.files-square-frame.files-window .files-titlebar,
window.files-square-frame.files-dialog-window .files-titlebar {
  border-top-left-radius: 0;
  border-top-right-radius: 0;
}
.files-theme-hc .files-row-selected .files-entry-icon,
.files-theme-hc .files-grid-selected .files-entry-icon,
.files-theme-hc .files-row-selected .files-selection-mark,
.files-theme-hc .files-grid-selected .files-selection-mark,
.files-theme-hc .files-row-selected .files-secondary,
.files-theme-hc .files-row-selected .files-row-name,
.files-theme-hc .files-row-selected .files-row-meta,
.files-theme-hc .files-grid-selected .files-grid-name,
.files-theme-hc .files-nav-current .files-control-label,
.files-theme-hc .files-nav-current .files-control-icon,
.files-theme-hc .files-bookmark-current .files-control-label,
.files-theme-hc .files-bookmark-current .files-control-icon,
.files-theme-hc .files-view-active .files-control-label,
.files-theme-hc .files-view-active .files-control-icon {
  color: @theme_selected_fg_color;
}
.files-theme-hc .files-current-pill {
  background-color: @theme_selected_fg_color;
}
"#;

fn render_template(palette: &Palette) -> String {
    TEMPLATE
        .replace("__SCOPE__", palette.scope)
        .replace("__FRAME__", palette.frame)
        .replace("__CONTENT__", palette.content)
        .replace("__CARD__", palette.card)
        .replace("__POPUP__", palette.popup)
        .replace("__BORDER__", palette.border)
        .replace("__SELECTED__", palette.selected)
        .replace("__ACCENT__", palette.accent)
        .replace("__TEXT__", palette.text)
        .replace("__SECONDARY__", palette.secondary)
        .replace("__ACTION_FG__", palette.action_foreground)
        .replace("__INFO__", palette.info)
        .replace("__WARNING__", palette.warning)
        .replace("__ERROR_FG__", palette.error_foreground)
        .replace("__ERROR__", palette.error)
        .replace("__SUCCESS__", palette.success)
        .replace("__FOCUS__", palette.focus)
        .replace("__MARKER__", palette.marker)
        .replace("__HOVER__", palette.hover)
        .replace("__ACTIVE__", palette.active)
        .replace("__BORDER_W__", palette.border_width)
        .replace("__FOCUS_W__", palette.focus_width)
        .replace("__R_CONTROL__", palette.control_radius)
        .replace("__R_SURFACE__", palette.surface_radius)
        .replace("__R_OUTER__", palette.outer_radius)
        .replace("__SHADOW__", palette.shadow)
}

pub fn build_css() -> String {
    let mut css = String::new();
    for palette in PALETTES {
        css.push_str(&render_template(palette));
    }
    css.push_str(BASE_CSS);
    css
}

static INSTALLED: Once = Once::new();

pub fn install_css() {
    INSTALLED.call_once(|| {
        let Some(display) = Display::default() else {
            return;
        };
        let provider = CssProvider::new();
        provider.load_from_data(&build_css());
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
        );
    });
}

fn apply_presentation_classes(
    widget: &impl IsA<gtk4::Widget>,
    presentation: Presentation,
    opaque: bool,
    material: bool,
) {
    for class in ["files-theme-light", "files-theme-dark", "files-theme-hc"] {
        widget.remove_css_class(class);
    }
    widget.add_css_class(match presentation.theme {
        Theme::Light => "files-theme-light",
        Theme::Dark => "files-theme-dark",
        Theme::HighContrast => "files-theme-hc",
    });
    set_class(widget, "files-opaque", opaque);
    set_class(widget, "files-no-shadow", presentation.no_shadow);
    set_class(widget, "files-square-frame", presentation.outer_square);
    set_class(widget, "files-material", material);
}

fn set_class(widget: &impl IsA<gtk4::Widget>, class: &str, active: bool) {
    if active {
        widget.add_css_class(class);
    } else {
        widget.remove_css_class(class);
    }
}

pub fn apply_window_presentation<W: IsA<gtk4::Widget>>(window: &W, presentation: Presentation) {
    apply_presentation_classes(
        window,
        presentation,
        presentation.titlebar_opaque,
        presentation.titlebar_material,
    );
}

pub fn apply_widget_presentation<W: IsA<gtk4::Widget>>(widget: &W, presentation: Presentation) {
    apply_presentation_classes(
        widget,
        presentation,
        presentation.titlebar_opaque,
        presentation.titlebar_material,
    );
}

pub fn apply_popover_presentation<W: IsA<gtk4::Widget>>(popover: &W, presentation: Presentation) {
    apply_presentation_classes(
        popover,
        presentation,
        presentation.popup_opaque,
        presentation.popup_material,
    );
}

pub fn icon_name_for(kind: crate::entry::EntryKind, name: &str) -> &'static str {
    match kind {
        crate::entry::EntryKind::Directory => "folder-symbolic",
        crate::entry::EntryKind::Symlink => "insert-link-symbolic",
        crate::entry::EntryKind::Other => "application-x-executable-symbolic",
        crate::entry::EntryKind::File => {
            if crate::entry::is_image_name(name) {
                "image-x-generic-symbolic"
            } else if name.ends_with(".md") || name.ends_with(".txt") {
                "text-x-generic-symbolic"
            } else {
                "application-x-executable-symbolic"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel(value: u8) -> f64 {
        let c = value as f64 / 255.0;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }

    fn luminance(hex: &str) -> f64 {
        let hex = hex.trim_start_matches('#');
        let r = u8::from_str_radix(&hex[0..2], 16).expect("red channel");
        let g = u8::from_str_radix(&hex[2..4], 16).expect("green channel");
        let b = u8::from_str_radix(&hex[4..6], 16).expect("blue channel");
        0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
    }

    fn contrast(foreground: &str, background: &str) -> f64 {
        let a = luminance(foreground);
        let b = luminance(background);
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    fn rgba_hex(color: gtk4::gdk::RGBA) -> String {
        format!(
            "#{:02X}{:02X}{:02X}",
            (color.red() * 255.0).round() as u8,
            (color.green() * 255.0).round() as u8,
            (color.blue() * 255.0).round() as u8
        )
    }

    fn resolved_system_colors(background: &str, foreground: &str) -> (String, String) {
        let probe = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let context = probe.style_context();
        let background = context
            .lookup_color(background)
            .map(rgba_hex)
            .expect("background system role");
        let foreground = context
            .lookup_color(foreground)
            .map(rgba_hex)
            .expect("foreground system role");
        (background, foreground)
    }

    fn pump_theme_reload() {
        let context = gtk4::glib::MainContext::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(120);
        while std::time::Instant::now() < deadline {
            while context.pending() {
                let _ = context.iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn reset_palette_properties(settings: &gtk4::Settings) {
        if settings.find_property("gtk-interface-contrast").is_some() {
            settings.reset_property("gtk-interface-contrast");
        }
        if settings.find_property("gtk-theme-name").is_some() {
            settings.reset_property("gtk-theme-name");
        }
        pump_theme_reload();
    }

    fn palette_sentinels(
        host_contrast: Option<i32>,
        host_theme: Option<&str>,
    ) -> (i32, &'static str) {
        let contrast =
            if host_contrast == Some(crate::ui::gtk_contrast_raw(crate::ui::GtkContrast::Less)) {
                crate::ui::gtk_contrast_raw(crate::ui::GtkContrast::More)
            } else {
                crate::ui::gtk_contrast_raw(crate::ui::GtkContrast::Less)
            };
        let theme = if host_theme == Some("Adwaita-dark") {
            "Adwaita"
        } else {
            "Adwaita-dark"
        };
        (contrast, theme)
    }

    struct HighContrastPaletteGuard {
        settings: gtk4::Settings,
        state: crate::ui::GtkPaletteState,
    }

    impl HighContrastPaletteGuard {
        fn activate() -> Self {
            let settings = gtk4::Settings::default().expect("default GTK settings");
            if crate::ui::gtk_enum_property_is_writable(&settings, "gtk-interface-contrast") {
                crate::ui::set_gtk_enum_property(
                    &settings,
                    "gtk-interface-contrast",
                    crate::ui::gtk_contrast_raw(crate::ui::GtkContrast::Unsupported),
                );
            } else if crate::ui::gtk_string_property(&settings, "gtk-theme-name").is_some() {
                settings.set_property("gtk-theme-name", "Default");
            }
            pump_theme_reload();
            let mut state = crate::ui::GtkPaletteState::read(Some(&settings));
            crate::ui::sync_gtk_high_contrast_palette(&settings, &mut state, true);
            pump_theme_reload();
            Self { settings, state }
        }
    }

    impl Drop for HighContrastPaletteGuard {
        fn drop(&mut self) {
            crate::ui::sync_gtk_high_contrast_palette(&self.settings, &mut self.state, false);
            if self
                .settings
                .find_property("gtk-interface-contrast")
                .is_some()
            {
                self.settings.reset_property("gtk-interface-contrast");
            }
            if self.settings.find_property("gtk-theme-name").is_some() {
                self.settings.reset_property("gtk-theme-name");
            }
            pump_theme_reload();
        }
    }

    struct OrdinaryPaletteGuard {
        settings: gtk4::Settings,
    }

    impl OrdinaryPaletteGuard {
        fn activate() -> Self {
            let settings = gtk4::Settings::default().expect("default GTK settings");
            if crate::ui::gtk_enum_property_is_writable(&settings, "gtk-interface-contrast") {
                crate::ui::set_gtk_enum_property(
                    &settings,
                    "gtk-interface-contrast",
                    crate::ui::gtk_contrast_raw(crate::ui::GtkContrast::Unsupported),
                );
            } else if crate::ui::gtk_string_property(&settings, "gtk-theme-name").is_some() {
                settings.set_property("gtk-theme-name", "Default");
            }
            pump_theme_reload();
            Self { settings }
        }
    }

    impl Drop for OrdinaryPaletteGuard {
        fn drop(&mut self) {
            if self
                .settings
                .find_property("gtk-interface-contrast")
                .is_some()
            {
                self.settings.reset_property("gtk-interface-contrast");
            }
            if self.settings.find_property("gtk-theme-name").is_some() {
                self.settings.reset_property("gtk-theme-name");
            }
            pump_theme_reload();
        }
    }

    struct IgnoredSystemWrites<'a> {
        inner: crate::ui::GtkPaletteEnvironment<'a>,
    }

    impl crate::ui::PaletteEnvironment for IgnoredSystemWrites<'_> {
        fn contrast_property(&self) -> crate::ui::PropertyState {
            crate::ui::PropertyState::PresentWritable
        }

        fn theme_name_property(&self) -> crate::ui::PropertyState {
            crate::ui::PropertyState::PresentWritable
        }

        fn read_contrast(&self) -> Option<i32> {
            self.inner.read_contrast()
        }

        fn read_theme_name(&self) -> Option<String> {
            self.inner.read_theme_name()
        }

        fn write_contrast(&mut self, _raw: i32) {}

        fn write_theme_name(&mut self, _name: &str) {}

        fn reset_contrast(&mut self) {}

        fn reset_theme_name(&mut self) {}

        fn resolve_palette(&mut self) -> Option<crate::ui::ResolvedPaletteColors> {
            self.inner.resolve_palette()
        }

        fn install_named_color_fallback(&mut self, state: &mut crate::ui::GtkPaletteState) -> bool {
            self.inner.install_named_color_fallback(state)
        }

        fn remove_named_color_fallback(&mut self, state: &mut crate::ui::GtkPaletteState) {
            self.inner.remove_named_color_fallback(state)
        }
    }

    /// Splits `css` into `(selector_list, body)` rules.
    fn css_rules(css: &str) -> Vec<(&str, &str)> {
        css.split('}')
            .filter_map(|rule| {
                let (selectors, body) = rule.split_once('{')?;
                Some((selectors.trim(), body.trim()))
            })
            .collect()
    }

    /// Finds the last rule whose selector list contains `selector` as one
    /// exact entry. Taking the last match mirrors cascade order so an
    /// override placed before the theme template cannot satisfy an assertion.
    fn css_rule_for<'a>(css: &'a str, selector: &str) -> Option<&'a str> {
        let mut found = None;
        let mut start = 0;
        for rule in css.split('}') {
            let end = (start + rule.len() + 1).min(css.len());
            if let Some((selectors, _)) = rule.split_once('{') {
                if selectors
                    .split(',')
                    .map(str::trim)
                    .any(|candidate| candidate == selector)
                {
                    found = Some(css[start..end].trim());
                }
            }
            start = end;
        }
        found
    }

    #[test]
    fn css_uses_only_shared_tokens_and_fallbacks() {
        let css = build_css();
        assert!(!css.contains(".luwe-"));
        assert!(!css.contains("transition"));
        for legacy in [
            "#EFF2F9", "#E6F1FC", "#D4DBE6", "#0F6CBD", "#1C2027", "#555E6B", "#9AA1AD", "#C8D0DE",
            "#7A8290", "#E1ECFC", "#E3E7F6", "#F2F5FB", "#EFF3FA", "#E3EAF5", "#F7F9FD", "#EEF2F9",
            "#E6F5EE", "#7A5A00", "#CDD4E0", "#E4E9F2",
        ] {
            assert!(!css.contains(legacy), "legacy value {legacy} still present");
        }
        for token in [
            "#F3F5FB",
            "#F8F9FC",
            "#FFFFFF",
            "#D7DCE8",
            "#E8F1FF",
            "#0067C0",
            "#1B1B1F",
            "#5D6470",
            "#1C1D20",
            "#202124",
            "#2B2D31",
            "#4A4D54",
            "#303F52",
            "#8AB4F8",
            "#F5F5F5",
            "#C4C7CC",
            "#14243A",
            "@theme_bg_color",
            "@theme_base_color",
            "@theme_selected_bg_color",
            "@theme_selected_fg_color",
        ] {
            assert!(css.contains(token), "token {token} missing from css");
        }
    }

    #[gtk4::test]
    fn text_tokens_meet_contrast_on_every_surface() {
        for palette in [&LIGHT, &DARK] {
            for surface in [palette.frame, palette.content, palette.card, palette.popup] {
                assert!(
                    contrast(palette.text, surface) >= 4.5,
                    "primary text contrast on {surface} in {}",
                    palette.scope
                );
                assert!(
                    contrast(palette.secondary, surface) >= 4.5,
                    "secondary text contrast on {surface} in {}",
                    palette.scope
                );
            }
            for state in [palette.info, palette.warning] {
                assert!(contrast(palette.text, state) >= 4.5);
                assert!(contrast(palette.secondary, state) >= 4.5);
            }
            assert!(contrast(palette.text, palette.selected) >= 4.5);
            assert!(contrast(palette.error_foreground, palette.error) >= 4.5);
            assert!(contrast(palette.secondary, palette.error) >= 4.5);
            assert!(contrast(palette.success, palette.card) >= 4.5);
            assert!(contrast(palette.action_foreground, palette.accent) >= 4.5);
            assert!(contrast(palette.accent, palette.content) >= 3.0);
            assert!(contrast(palette.focus, palette.content) >= 3.0);
            assert!(contrast(palette.focus, palette.card) >= 3.0);
        }

        assert_eq!(HIGH_CONTRAST.frame, "@theme_bg_color");
        assert_eq!(HIGH_CONTRAST.content, "@theme_base_color");
        assert_eq!(HIGH_CONTRAST.selected, "@theme_selected_bg_color");
        assert_eq!(HIGH_CONTRAST.focus, "@theme_selected_bg_color");
        assert_eq!(HIGH_CONTRAST.text, "@theme_fg_color");
        assert_eq!(HIGH_CONTRAST.secondary, "@theme_fg_color");
        assert_eq!(HIGH_CONTRAST.action_foreground, "@theme_selected_fg_color");
        assert_eq!(HIGH_CONTRAST.marker, "@theme_selected_fg_color");

        // High contrast resolves Highlight/HighlightText from the GTK system
        // palette the observer activates for the live desktop preference.
        let guard = HighContrastPaletteGuard::activate();
        let (selected_bg, selected_fg) =
            resolved_system_colors("theme_selected_bg_color", "theme_selected_fg_color");
        assert!(
            contrast(&selected_fg, &selected_bg) >= 4.5,
            "high-contrast selected text {selected_fg} on {selected_bg} must reach 4.5:1"
        );
        let (base, text) = resolved_system_colors("theme_base_color", "theme_fg_color");
        assert!(
            contrast(&text, &base) >= 4.5,
            "high-contrast primary text {text} on {base} must reach 4.5:1"
        );
        let (frame, text) = resolved_system_colors("theme_bg_color", "theme_fg_color");
        assert!(
            contrast(&text, &frame) >= 4.5,
            "high-contrast frame text {text} on {frame} must reach 4.5:1"
        );
        assert!(
            contrast(&selected_bg, &base) >= 3.0,
            "high-contrast focus and marker {selected_bg} on {base} must reach 3:1"
        );
        drop(guard);
        let (released_bg, released_fg) =
            resolved_system_colors("theme_selected_bg_color", "theme_selected_fg_color");
        assert!(
            contrast(&released_fg, &released_bg) < 4.5,
            "dropping the high-contrast guard must release the palette back to the host"
        );

        // A host whose GTK settings accepts or exposes the properties but
        // drops the writes leaves the ordinary Highlight pair. The fallback
        // must supply the HighContrast palette and remove it on withdrawal.
        let ordinary = OrdinaryPaletteGuard::activate();
        let (ordinary_bg, ordinary_fg) =
            resolved_system_colors("theme_selected_bg_color", "theme_selected_fg_color");
        assert!(
            contrast(&ordinary_fg, &ordinary_bg) < 4.5,
            "the fallback check requires an ordinary host palette, got {ordinary_fg} on {ordinary_bg}"
        );
        let settings = gtk4::Settings::default().expect("default GTK settings");
        let mut env = IgnoredSystemWrites {
            inner: crate::ui::GtkPaletteEnvironment::new(&settings),
        };
        let mut state = crate::ui::GtkPaletteState::read(Some(&settings));
        let outcome = crate::ui::sync_high_contrast_palette(&mut env, &mut state, true);
        let (fallback_bg, fallback_fg) =
            resolved_system_colors("theme_selected_bg_color", "theme_selected_fg_color");
        assert!(
            contrast(&fallback_fg, &fallback_bg) >= 4.5,
            "high-contrast fallback selected text {fallback_fg} on {fallback_bg} must reach 4.5:1"
        );
        assert_eq!(outcome, crate::ui::HighContrastOutcome::NamedColorFallback);
        let (base, text) = resolved_system_colors("theme_base_color", "theme_fg_color");
        assert!(
            contrast(&text, &base) >= 4.5,
            "high-contrast fallback primary text {text} on {base} must reach 4.5:1"
        );
        let (frame, text) = resolved_system_colors("theme_bg_color", "theme_fg_color");
        assert!(
            contrast(&text, &frame) >= 4.5,
            "high-contrast fallback frame text {text} on {frame} must reach 4.5:1"
        );
        assert!(
            contrast(&fallback_bg, &base) >= 3.0,
            "high-contrast fallback focus and marker {fallback_bg} on {base} must reach 3:1"
        );
        let outcome = crate::ui::sync_high_contrast_palette(&mut env, &mut state, false);
        assert_eq!(outcome, crate::ui::HighContrastOutcome::NotNeeded);
        let (released_bg, released_fg) =
            resolved_system_colors("theme_selected_bg_color", "theme_selected_fg_color");
        assert!(
            contrast(&released_fg, &released_bg) < 4.5,
            "withdrawing high contrast must remove the named-color fallback"
        );
        drop(ordinary);
        let (restored_bg, restored_fg) =
            resolved_system_colors("theme_selected_bg_color", "theme_selected_fg_color");
        assert!(
            contrast(&restored_fg, &restored_bg) < 4.5,
            "dropping the ordinary guard must release its application palette override"
        );
    }

    #[test]
    fn light_and_dark_scopes_use_the_shared_surface_and_radius_tokens() {
        let light = render_template(&LIGHT);
        assert!(light.contains("window.files-window.files-theme-light"));
        assert!(light.contains("background-color: #F3F5FB;"));
        assert!(light.contains("background-color: #F8F9FC;"));
        assert!(light.contains("background-color: #FFFFFF;"));
        assert!(light.contains("border: 1px solid #D7DCE8;"));
        assert!(light.contains("border-radius: 8px;"));
        assert!(light.contains("border-radius: 12px;"));

        let dark = render_template(&DARK);
        assert!(dark.contains("window.files-window.files-theme-dark"));
        assert!(dark.contains("background-color: #1C1D20;"));
        assert!(dark.contains("background-color: #202124;"));
        assert!(dark.contains("background-color: #2B2D31;"));
        assert!(dark.contains("background-color: #303F52;"));
        assert!(dark.contains("border: 1px solid #4A4D54;"));
        assert!(!dark.contains(".files-theme-light"));
    }

    #[test]
    fn high_contrast_template_uses_system_roles_without_light_or_dark_hex_values() {
        let high_contrast = render_template(&HIGH_CONTRAST);
        assert!(high_contrast.contains("window.files-window.files-theme-hc"));
        assert!(high_contrast.contains("background-color: @theme_bg_color;"));
        assert!(high_contrast.contains("background-color: @theme_base_color;"));
        assert!(high_contrast.contains("background-color: @theme_selected_bg_color;"));
        assert!(high_contrast.contains("color: @theme_selected_fg_color;"));
        assert!(high_contrast.contains("box-shadow: none;"));
        assert!(high_contrast.contains("border-radius: 2px;"));
        assert!(!high_contrast.contains("#F3F5FB"));
        assert!(!high_contrast.contains("#0067C0"));
        assert!(!high_contrast.contains("#1B1B1F"));
    }

    #[test]
    fn decorative_fallbacks_keep_inner_roles_and_keep_selection_and_focus_separate() {
        let css = build_css();
        let dialog_no_shadow = css_rule_for(&css, "window.files-dialog-window.files-no-shadow")
            .expect("dialog no-shadow rule");
        assert!(dialog_no_shadow.contains("box-shadow: none;"));
        let window_no_shadow = css_rule_for(&css, "window.files-window.files-no-shadow")
            .expect("window no-shadow rule");
        assert!(window_no_shadow.contains("box-shadow: none;"));
        let popover_no_shadow =
            css_rule_for(&css, "popover.files-popover.files-no-shadow > contents")
                .expect("popover no-shadow rule");
        assert!(popover_no_shadow.contains("box-shadow: none;"));
        let window_square = css_rule_for(&css, "window.files-square-frame.files-window")
            .expect("window square rule");
        assert!(window_square.contains("border-radius: 0;"));
        let dialog_square = css_rule_for(&css, "window.files-square-frame.files-dialog-window")
            .expect("dialog square rule");
        assert!(dialog_square.contains("border-radius: 0;"));
        let titlebar_square = css_rule_for(
            &css,
            "window.files-square-frame.files-window .files-titlebar",
        )
        .expect("titlebar square rule");
        assert!(titlebar_square.contains("border-top-left-radius: 0;"));
        assert!(titlebar_square.contains("border-top-right-radius: 0;"));
        assert!(css.contains(".files-theme-hc .files-row-selected .files-selection-mark"));
        assert!(css.contains("outline: 2px solid #0067C0;\n  outline-offset: 2px;"));
        assert!(css.contains("background-color: #E8F1FF;"));
        assert!(css.contains("outline: 2px solid #0067C0;"));
        assert!(!css.contains("outline-offset: 0"));
    }

    #[test]
    fn no_shadow_override_wins_over_dialog_and_popover_templates_in_cascade() {
        let css = build_css();
        let dialog_template = css_rule_for(&css, "window.files-dialog-window.files-theme-light")
            .expect("light dialog template rule");
        assert!(dialog_template.contains("box-shadow: 0 8px 24px rgba(7, 24, 61, 0.14);"));
        let dialog_override = css_rule_for(&css, "window.files-dialog-window.files-no-shadow")
            .expect("dialog no-shadow override");
        assert!(dialog_override.contains("box-shadow: none;"));
        let template_at = css
            .find("window.files-dialog-window.files-theme-light")
            .expect("dialog template offset");
        let override_at = css
            .find("window.files-dialog-window.files-no-shadow")
            .expect("dialog override offset");
        assert!(
            override_at > template_at,
            "the no-shadow rule must follow the dialog template so it wins the cascade"
        );
        let popover_template =
            css_rule_for(&css, "popover.files-popover.files-theme-light > contents")
                .expect("light popover template rule");
        assert!(popover_template.contains("box-shadow: 0 8px 24px rgba(7, 24, 61, 0.14);"));
        let popover_override =
            css_rule_for(&css, "popover.files-popover.files-no-shadow > contents")
                .expect("popover no-shadow override");
        assert!(popover_override.contains("box-shadow: none;"));
        let popover_template_at = css
            .find("popover.files-popover.files-theme-light > contents")
            .expect("popover template offset");
        let popover_override_at = css
            .find("popover.files-popover.files-no-shadow > contents")
            .expect("popover override offset");
        assert!(
            popover_override_at > popover_template_at,
            "the no-shadow rule must follow the popover template so it wins the cascade"
        );
    }

    #[test]
    fn wide_rows_use_content_and_narrow_rows_use_card() {
        let css = build_css();
        let center = css_rule_for(&css, ".files-theme-light .files-center").expect("light center");
        assert!(center.contains("background-color: #F8F9FC;"));
        let wide =
            css_rule_for(&css, ".files-theme-light .files-collection-row").expect("light wide row");
        assert!(wide.contains("background-color: transparent;"));
        let narrow = css_rule_for(
            &css,
            ".files-theme-light .files-narrow .files-collection-row",
        )
        .expect("light narrow row");
        assert!(narrow.contains("background-color: #FFFFFF;"));
        assert!(narrow.contains("border: 1px solid #D7DCE8;"));
        let dark_narrow = css_rule_for(
            &css,
            ".files-theme-dark .files-narrow .files-collection-row",
        )
        .expect("dark narrow row");
        assert!(dark_narrow.contains("background-color: #2B2D31;"));
        assert!(dark_narrow.contains("border: 1px solid #4A4D54;"));
        let dark_wide =
            css_rule_for(&css, ".files-theme-dark .files-collection-row").expect("dark wide row");
        assert!(dark_wide.contains("background-color: transparent;"));
        assert!(
            LIGHT.card != LIGHT.content && DARK.card != DARK.content,
            "card and content must stay distinct roles in both themes"
        );
    }

    #[test]
    fn current_view_marker_uses_selected_background_and_inset_marker() {
        let css = build_css();
        let light = css_rule_for(
            &css,
            ".files-theme-light .files-view-active .files-control-visual",
        )
        .expect("light current view rule");
        assert!(light.contains("background-color: #E8F1FF;"));
        assert!(light.contains("border-color: #D7DCE8;"));
        assert!(light.contains("box-shadow: inset 0 -3px #0067C0;"));
        let dark = css_rule_for(
            &css,
            ".files-theme-dark .files-view-active .files-control-visual",
        )
        .expect("dark current view rule");
        assert!(dark.contains("background-color: #303F52;"));
        assert!(dark.contains("box-shadow: inset 0 -3px #8AB4F8;"));
    }

    #[test]
    fn menu_focus_only_outlines_and_does_not_restyle_selected_rows() {
        let css = build_css();
        for rule in css_rules(&css) {
            let (selectors, body) = rule;
            let mentions_menu = selectors.contains(".files-menu-item");
            let mentions_selection = selectors.contains(".files-row-selected")
                || selectors.contains(".files-grid-selected")
                || selectors.contains(".files-row-focused")
                || selectors.contains(".files-grid-focused");
            assert!(
                !(mentions_menu && mentions_selection),
                "menu focus must not restyle selection or row focus: {selectors}"
            );
            if selectors.contains(".files-menu-item:focus") {
                assert!(
                    !body.contains("background-color"),
                    "menu item keyboard focus must keep the popup background: {selectors}"
                );
            }
        }
        let selected = css_rule_for(&css, ".files-theme-light .files-row-selected")
            .expect("light selected rule");
        assert!(selected.contains("background-color: #E8F1FF;"));
        assert!(!selected.contains("outline"));
        let focused =
            css_rule_for(&css, ".files-theme-light .files-row-focused").expect("light focus rule");
        assert!(focused.contains("outline: 2px solid #0067C0;"));
        assert!(!focused.contains("background-color"));
        let hc_selected = css_rule_for(&css, ".files-theme-hc .files-row-selected .files-row-name")
            .expect("hc selected name rule");
        assert!(hc_selected.contains("color: @theme_selected_fg_color;"));
    }

    #[test]
    fn high_contrast_selected_text_uses_highlight_text_in_wide_and_narrow_rows() {
        let css = build_css();
        for selector in [
            ".files-theme-hc .files-row-selected .files-row-name",
            ".files-theme-hc .files-row-selected .files-row-meta",
            ".files-theme-hc .files-row-selected .files-selection-mark",
            ".files-theme-hc .files-grid-selected .files-grid-name",
        ] {
            let rule = css_rule_for(&css, selector).expect("selected row rule");
            assert!(
                rule.contains("color: @theme_selected_fg_color;"),
                "{selector} must use HighlightText, got: {rule}"
            );
        }
    }

    #[test]
    fn disabled_buttons_use_solid_content_secondary_and_border_without_dashed_lines() {
        let css = build_css();
        assert!(!css.contains("dashed"));
        for (selector, accent) in [
            (
                ".files-theme-light .files-primary-button .files-control-visual",
                "#0067C0",
            ),
            (
                ".files-theme-dark .files-primary-button .files-control-visual",
                "#8AB4F8",
            ),
        ] {
            let rule = css_rule_for(&css, selector).expect("enabled primary rule");
            assert!(
                rule.contains(&format!("background-color: {accent};")),
                "{selector} must use accent.action before being disabled"
            );
        }
        for scope in [
            (
                ".files-theme-light .files-primary-button:disabled .files-control-visual",
                "#F8F9FC",
                "#D7DCE8",
            ),
            (
                ".files-theme-dark .files-primary-button:disabled .files-control-visual",
                "#202124",
                "#4A4D54",
            ),
        ] {
            let (selector, background, border) = scope;
            let rule = css_rule_for(&css, selector).expect("disabled button rule");
            assert!(rule.contains(&format!("background-color: {background};")));
            assert!(rule.contains(&format!("border-color: {border};")));
            assert!(rule.contains("box-shadow: none;"));
            assert!(rule.contains("background-image: none;"));
            assert!(!rule.contains("dashed"));
        }
        for scope in [
            (
                ".files-theme-light .files-visual-button:disabled .files-control-label",
                "#5D6470",
            ),
            (
                ".files-theme-dark .files-visual-button:disabled .files-control-label",
                "#C4C7CC",
            ),
        ] {
            let (selector, text) = scope;
            let rule = css_rule_for(&css, selector).expect("disabled label rule");
            assert!(rule.contains(&format!("color: {text};")));
        }
        for selector in [
            ".files-theme-light .files-visual-button:disabled .files-control-icon",
            ".files-theme-dark .files-visual-button:disabled .files-control-icon",
        ] {
            assert!(
                css.contains(selector),
                "disabled symbolic icon must share the disabled text role: {selector}"
            );
        }
        let reason = css_rule_for(&css, ".files-theme-light .files-button-reason")
            .expect("light disabled reason rule");
        assert!(reason.contains("color: #5D6470;"));
        let reason_dark = css_rule_for(&css, ".files-theme-dark .files-button-reason")
            .expect("dark disabled reason rule");
        assert!(reason_dark.contains("color: #C4C7CC;"));
    }

    #[test]
    fn role_bindings_are_exact_for_selection_focus_and_command_bar() {
        let css = build_css();
        let selected_light =
            css_rule_for(&css, ".files-theme-light .files-row-selected").expect("light selected");
        assert!(selected_light.contains("background-color: #E8F1FF;"));
        let selected_dark =
            css_rule_for(&css, ".files-theme-dark .files-row-selected").expect("dark selected");
        assert!(selected_dark.contains("background-color: #303F52;"));
        let focus_light =
            css_rule_for(&css, ".files-theme-light .files-row-focused").expect("light focus");
        assert!(focus_light.contains("outline: 2px solid #0067C0;"));
        assert!(focus_light.contains("outline-offset: 2px;"));
        let focus_dark =
            css_rule_for(&css, ".files-theme-dark .files-row-focused").expect("dark focus");
        assert!(focus_dark.contains("outline: 2px solid #8AB4F8;"));
        let focus_hc = css_rule_for(&css, ".files-theme-hc .files-row-focused").expect("hc focus");
        assert!(focus_hc.contains("outline: 3px solid @theme_selected_bg_color;"));
        let primary_light = css_rule_for(
            &css,
            ".files-theme-light .files-primary-button .files-control-visual",
        )
        .expect("light primary");
        assert!(primary_light.contains("background-color: #0067C0;"));
        let primary_dark = css_rule_for(
            &css,
            ".files-theme-dark .files-primary-button .files-control-visual",
        )
        .expect("dark primary");
        assert!(primary_dark.contains("background-color: #8AB4F8;"));
    }

    #[gtk4::test]
    fn palette_guards_release_the_application_source_on_drop() {
        let settings = gtk4::Settings::default().expect("default GTK settings");
        reset_palette_properties(&settings);
        assert!(
            crate::ui::gtk_enum_property_is_writable(&settings, "gtk-interface-contrast"),
            "this guard check requires GTK's writable contrast property"
        );
        let host_contrast = crate::ui::gtk_enum_property(&settings, "gtk-interface-contrast");
        let host_theme = crate::ui::gtk_string_property(&settings, "gtk-theme-name");
        let (sentinel_contrast, sentinel_theme) =
            palette_sentinels(host_contrast, host_theme.as_deref());

        for guard in ["high-contrast", "ordinary"] {
            crate::ui::set_gtk_enum_property(
                &settings,
                "gtk-interface-contrast",
                sentinel_contrast,
            );
            settings.set_property("gtk-theme-name", sentinel_theme);
            pump_theme_reload();
            if guard == "high-contrast" {
                drop(HighContrastPaletteGuard::activate());
            } else {
                drop(OrdinaryPaletteGuard::activate());
            }
            pump_theme_reload();
            assert_ne!(
                crate::ui::gtk_enum_property(&settings, "gtk-interface-contrast"),
                Some(sentinel_contrast),
                "dropping the {guard} guard must reset the application source instead of restoring the pre-existing application value"
            );
            assert_eq!(
                crate::ui::gtk_enum_property(&settings, "gtk-interface-contrast"),
                host_contrast,
                "dropping the {guard} guard must leave the palette at the host contrast value"
            );
            assert_ne!(
                crate::ui::gtk_string_property(&settings, "gtk-theme-name"),
                Some(sentinel_theme.to_string()),
                "dropping the {guard} guard must reset the theme-name source instead of restoring the pre-existing application value"
            );
            assert_eq!(
                crate::ui::gtk_string_property(&settings, "gtk-theme-name"),
                host_theme,
                "dropping the {guard} guard must leave the palette at the host theme name"
            );
        }

        crate::ui::set_gtk_enum_property(&settings, "gtk-interface-contrast", sentinel_contrast);
        settings.set_property("gtk-theme-name", sentinel_theme);
        pump_theme_reload();
        reset_palette_properties(&settings);
        assert_eq!(
            crate::ui::gtk_enum_property(&settings, "gtk-interface-contrast"),
            host_contrast,
            "the released palette property must read the host contrast again in the same process"
        );
        assert_eq!(
            crate::ui::gtk_string_property(&settings, "gtk-theme-name"),
            host_theme,
            "the released palette property must read the host theme name again in the same process"
        );
    }
}
