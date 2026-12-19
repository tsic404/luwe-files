use gtk4::gdk::Display;
use gtk4::{CssProvider, STYLE_PROVIDER_PRIORITY_APPLICATION};
use std::sync::Once;

const CSS: &str = r#"
.files-window {
  background-color: #EFF2F9;
  color: #1C2027;
}
headerbar.files-titlebar {
  min-height: 44px;
  padding: 0 8px;
  background-image: linear-gradient(100deg, #E1ECFC, #EFF2F9 55%, #E3E7F6);
  border-bottom: 1px solid #D4DBE6;
  box-shadow: none;
}
.files-titlebar-heading {
  border-radius: 4px;
}
.files-titlebar-heading:focus {
  outline: 2px solid #0067C0;
  outline-offset: 2px;
}
.files-titlebar windowcontrols {
  margin: 0;
}
.files-titlebar windowcontrols button {
  min-width: 48px;
  min-height: 48px;
  padding: 0;
  margin: 0;
  border: none;
  border-radius: 0;
  background-color: transparent;
  background-image: none;
  box-shadow: none;
  color: #1C2027;
}
.files-titlebar windowcontrols button:hover {
  background-color: rgba(0, 0, 0, 0.06);
}
.files-titlebar windowcontrols button:active {
  background-color: rgba(0, 0, 0, 0.12);
}
.files-titlebar windowcontrols button:focus {
  outline: 2px solid #0067C0;
  outline-offset: -2px;
}
.files-titlebar-icon {
  color: #E39A1A;
}
.files-titlebar-title {
  font-size: 13px;
  font-weight: 500;
  color: #1C2027;
}
.files-content {
  background-color: #EFF2F9;
  color: #1C2027;
}
.files-content button,.files-dialog-window button {
  min-height: 0;
  min-width: 0;
  padding: 8px;
  border: none;
  border-radius: 8px;
  background-color: transparent;
  background-image: none;
  box-shadow: none;
  color: #1C2027;
  font-size: 14px;
}
.files-content button:hover,.files-dialog-window button:hover {
  background-color: transparent;
}
.files-content button:active,.files-dialog-window button:active {
  background-color: transparent;
}
.files-content button:focus,.files-dialog-window button:focus {
  outline: 2px solid #0067C0;
  outline-offset: -2px;
}
.files-content button:disabled,.files-dialog-window button:disabled {
  color: #9AA1AD;
}
.files-content button.files-visual-button,
.files-dialog-window button.files-visual-button {
  min-width: 48px;
  min-height: 48px;
}
.files-control-visual {
  min-height: 20px;
  min-width: 20px;
  padding: 6px 6px;
  border-radius: 5px;
  border: 1px solid transparent;
  background-color: transparent;
  color: #1C2027;
}
.files-control-icon {
  color: #0F6CBD;
}
.files-control-label {
  font-size: 14px;
  color: #1C2027;
}
.files-visual-button:hover .files-control-visual {
  background-color: #EFF3FA;
}
.files-visual-button:active .files-control-visual {
  background-color: #E3EAF5;
}
.files-visual-button:disabled .files-control-label {
  color: #9AA1AD;
}
.files-visual-button:disabled .files-control-icon {
  color: #A8AFBB;
}
.files-surface-button .files-control-visual {
  background-color: #FFFFFF;
  border: 1px solid #D4DBE6;
  border-radius: 5px;
  padding: 6px 12px;
}
.files-surface-button:hover .files-control-visual {
  background-color: #F7F9FD;
}
.files-surface-button:active .files-control-visual {
  background-color: #EEF2F9;
}
.files-command-button .files-control-visual {
  border: none;
  border-radius: 5px;
  padding: 6px 6px;
}
.files-content button.files-command-button {
  padding: 8px 2px;
}
.files-command-button:hover .files-control-visual {
  background-color: #EFF3FA;
}
.files-view-active .files-control-visual {
  background-color: #E6F1FC;
  box-shadow: inset 0 -3px #0F6CBD;
}
.files-view-active .files-control-label {
  color: #1C2027;
}
.files-header {
  background-color: #EFF2F9;
  padding: 6px 12px 8px 12px;
}
.files-page-title {
  font-size: 24px;
  font-weight: 600;
  color: #1C2027;
}
.files-page-subtitle {
  font-size: 14px;
  color: #555E6B;
}
.files-navrow {
  background-image: linear-gradient(100deg, #E1ECFC, #EFF2F9 55%, #E3E7F6);
  padding: 6px 12px;
  border-bottom: 1px solid #D4DBE6;
}
.files-pathbar,.files-searchbar {
  padding: 0;
}
.files-path-field {
  background-color: #FFFFFF;
  border: 1px solid #D4DBE6;
  border-radius: 5px;
  min-height: 32px;
  padding: 0 4px;
}
.files-search-field {
  background-color: #FFFFFF;
  border: 1px solid #D4DBE6;
  border-radius: 5px;
  min-height: 32px;
  padding: 0 6px;
}
.files-search-icon {
  color: #555E6B;
}
.files-path-field:focus-within,.files-search-field:focus-within {
  border-color: #0F6CBD;
}
.files-content entry,.files-dialog-window entry {
  min-height: 32px;
  padding: 0 8px;
  border: 1px solid #C8D0DE;
  border-radius: 5px;
  background-color: #FFFFFF;
  box-shadow: none;
  color: #1C2027;
  font-size: 14px;
}
.files-content entry:focus,.files-dialog-window entry:focus {
  border-color: #0F6CBD;
  box-shadow: inset 0 -2px #0F6CBD;
}
.files-content .files-path-field entry,
.files-content .files-search-field entry,
.files-content .files-path-field entry:focus,
.files-content .files-search-field entry:focus {
  min-height: 30px;
  padding: 0 4px;
  border: none;
  border-radius: 0;
  background-color: transparent;
  box-shadow: none;
  color: #1C2027;
  font-size: 14px;
}
.files-content button.files-crumb {
  min-height: 48px;
  min-width: 48px;
  padding: 8px 4px;
  margin: -8px 0;
  border-radius: 4px;
  background-color: transparent;
  font-size: 14px;
}
.files-crumb .files-control-visual {
  padding: 6px 6px;
  border: none;
}
.files-path-sep {
  color: #7A8290;
  font-size: 13px;
}
.files-path-actions {
  padding: 0;
}
.files-commandbar {
  background-color: #FFFFFF;
  border-bottom: 1px solid #D4DBE6;
  padding: 2px 12px;
}
.files-command-scroller {
  background-color: transparent;
}
.files-switch-track {
  min-width: 36px;
  min-height: 16px;
  padding: 2px;
  border-radius: 10px;
  border: 1px solid #6B7280;
  background-color: #EFF2F9;
}
.files-switch-thumb {
  min-width: 12px;
  min-height: 12px;
  border-radius: 7px;
  background-color: #555E6B;
}
.files-switch-on .files-switch-track {
  background-color: #0F6CBD;
  border-color: #0F6CBD;
}
.files-switch-on .files-switch-thumb {
  background-color: #FFFFFF;
}
.files-switch-state {
  font-size: 13px;
  color: #555E6B;
}
.files-surface {
  background-color: #FFFFFF;
  border-radius: 8px;
  border: 1px solid #D4DBE6;
}
.files-sidebar {
  background-color: #FFFFFF;
  border-right: 1px solid #D4DBE6;
  padding: 8px;
  min-width: 196px;
}
.files-narrow .files-sidebar {
  min-width: 0;
  border-right: none;
}
.files-center {
  background-color: #FFFFFF;
  padding: 2px 12px 8px 12px;
}
.files-properties {
  background-color: #FFFFFF;
  border-left: 1px solid #D4DBE6;
  padding: 12px 16px;
  min-width: 264px;
}
.files-narrow .files-properties {
  min-width: 0;
  border-left: none;
  padding: 8px 12px;
}
.files-statusbar {
  padding: 8px 16px;
  color: #555E6B;
  border-top: 1px solid #D4DBE6;
  background-color: #FFFFFF;
  font-size: 13px;
}
.files-secondary {
  color: #555E6B;
  font-size: 13px;
}
.files-button-reason {
  padding: 0 2px 0 0;
}
.files-center .luwe-light,.files-commandbar .luwe-light {
  padding: 0;
  background-color: transparent;
}
.files-center flowbox > flowboxchild,.files-commandbar flowbox > flowboxchild {
  padding: 0;
  margin: 0;
}
.files-content .luwe-light button {
  min-height: 32px;
  padding: 8px 12px;
  border: 1px solid #D4DBE6;
  border-radius: 5px;
  background-color: #FFFFFF;
}
.files-collection-row {
  min-height: 40px;
  padding: 4px 8px;
  border-radius: 5px;
  background-color: #FFFFFF;
  border: 1px solid transparent;
}
.files-list-header {
  padding: 4px 8px;
}
.files-collection-row:hover {
  background-color: #F2F5FB;
}
.files-row-selected {
  background-color: #E6F1FC;
  border: 1px solid transparent;
  box-shadow: inset 3px 0 #0F6CBD;
}
.files-row-focused {
  outline: 2px solid #0067C0;
  outline-offset: -2px;
}
.files-grid-item {
  min-width: 136px;
  min-height: 140px;
  padding: 8px 10px;
  border-radius: 6px;
  background-color: transparent;
  border: 1px solid transparent;
}
.files-grid-item:hover {
  background-color: #F4F7FC;
}
.files-grid-selected {
  background-color: #E6F1FC;
  border: 1px solid transparent;
}
.files-grid-focused {
  outline: 2px solid #0067C0;
  outline-offset: -2px;
}
.files-entry-icon {
  color: #0F6CBD;
}
.files-icon-folder {
  color: #E39A1A;
}
.files-icon-image {
  color: #0F6CBD;
}
.files-icon-file {
  color: #3E6FD6;
}
.files-grid-name {
  font-size: 14px;
  color: #1C2027;
}
.files-grid-meta {
  font-size: 13px;
}
.files-grid-visual {
  margin: 2px 0;
}
.files-selection-mark {
  font-weight: 700;
  color: #0F6CBD;
  min-width: 16px;
  min-height: 16px;
}
.files-pane-title {
  font-weight: 600;
  font-size: 15px;
  color: #1C2027;
}
.files-properties-title {
  font-weight: 600;
  font-size: 20px;
  color: #1C2027;
}
.files-properties-preview {
  min-height: 140px;
  padding: 12px;
  border-radius: 6px;
  border: 1px solid #E4E9F2;
  background-color: #F7F9FD;
}
.files-narrow .files-properties-preview {
  min-height: 100px;
}
.files-properties-name {
  font-size: 14px;
  font-weight: 600;
  color: #1C2027;
}
.files-properties-sub {
  font-size: 13px;
  color: #555E6B;
}
.files-empty-title {
  font-size: 18px;
  font-weight: 600;
  color: #1C2027;
}
.files-error-text {
  color: #B3261E;
}
.files-warning-text {
  color: #7A5A00;
}
.files-success-text {
  color: #087F5B;
}
.files-bookmark-row,.files-nav-item {
  padding: 0;
  border-radius: 5px;
}
.files-bookmark-row .files-control-visual {
  padding: 6px 8px;
  border-radius: 5px;
}
.files-bookmark-current .files-control-visual {
  background-color: #E6F1FC;
  box-shadow: inset 3px 0 #0F6CBD;
}
.files-nav-item .files-control-visual {
  padding: 6px 8px;
  border-radius: 5px;
}
.files-nav-current .files-control-visual {
  background-color: #E6F1FC;
  box-shadow: inset 3px 0 #0F6CBD;
}
.files-sidebar-title {
  font-size: 14px;
  font-weight: 600;
  color: #555E6B;
  padding: 12px 8px 4px 8px;
}
.files-sidebar .files-secondary {
  padding: 0 8px;
}
.files-property-row {
  padding: 2px 0;
}
.files-property-label {
  color: #555E6B;
  font-size: 13px;
  min-width: 76px;
}
.files-property-value {
  font-size: 14px;
  color: #1C2027;
}
.files-menu-title {
  font-weight: 600;
  font-size: 14px;
  color: #555E6B;
  padding: 6px 8px;
}
.files-menu-separator {
  min-height: 1px;
  background-color: #D4DBE6;
  margin: 4px 0;
}
.files-content button.files-menu-item {
  padding: 8px 4px;
  border-radius: 5px;
}
.files-content button.files-menu-item .files-control-visual {
  border: none;
  background-color: transparent;
  padding: 6px 8px;
}
.files-content button.files-menu-item:hover .files-control-visual {
  background-color: #EFF3FA;
}
.files-popover {
  background-color: #FFFFFF;
  border: 1px solid #CDD4E0;
  border-radius: 8px;
  padding: 6px;
}
.files-popover list row {
  border-radius: 4px;
}
.files-popover list row:hover {
  background-color: #F2F5FB;
}
.files-popover list row:selected {
  background-color: #E6F1FC;
  color: #1C2027;
}
.files-popover list row:focus {
  outline: 2px solid #0067C0;
  outline-offset: -2px;
}
.files-banner-info {
  background-color: #E8F1FF;
  padding: 10px 12px;
  border-radius: 8px;
  margin: 6px 12px 0 12px;
}
.files-banner-warning {
  background-color: #FFF4D6;
  padding: 10px 12px;
  border-radius: 8px;
  margin: 6px 12px 0 12px;
}
.files-banner-error {
  background-color: #FFEBED;
  padding: 10px 12px;
  border-radius: 8px;
  margin: 6px 12px 0 12px;
}
.files-banner-success {
  background-color: #E6F5EE;
  padding: 10px 12px;
  border-radius: 8px;
  margin: 6px 12px 0 12px;
}
.files-feedback-icon {
  color: #1C2027;
}
.files-badge {
  font-size: 12px;
  padding: 2px 8px;
  border-radius: 10px;
  background-color: #FFF4D6;
  color: #7A5A00;
}
.files-dialog-window {
  background-color: #FFFFFF;
  color: #1C2027;
}
.files-dialog-body {
  padding: 20px;
}
.files-dialog-title {
  font-size: 20px;
  font-weight: 600;
  color: #1C2027;
}
.files-selected-count {
  font-weight: 600;
  color: #1C2027;
}
.files-content checkbutton {
  min-height: 40px;
  padding: 4px 8px;
  border-radius: 4px;
}
.files-content checkbutton:focus {
  outline: 2px solid #0067C0;
  outline-offset: -2px;
}
"#;

static INSTALLED: Once = Once::new();

pub fn install_css() {
    INSTALLED.call_once(|| {
        let Some(display) = Display::default() else {
            return;
        };
        let provider = CssProvider::new();
        provider.load_from_data(CSS);
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
        );
    });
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
