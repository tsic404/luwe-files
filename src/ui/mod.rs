pub mod collection;
pub mod render;
pub mod theme;

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use gtk4::glib::translate::{ToGlibPtr, ToGlibPtrMut};
use gtk4::prelude::*;
use gtk4::{
    gdk, gio, glib, Application, ApplicationWindow, Box as GtkBox, HeaderBar, Image, Label,
    Orientation,
};
use luwe_sdk_controls::{
    AccessibilityPreferences, DisplayTokens, MessageSeverity, Theme, UserEventKind, View,
};

use crate::actions::{evaluate, ActionRequest, FileAction, RealActionFs};
use crate::bookmarks::{BookmarkController, FileBookmarkStore};
use crate::browse::{BrowseState, DirectorySnapshot, UnavailableReason};
use crate::entry::{format_size_optional, Entry, EntryId, EntryKind};
use crate::filesystem::local::{
    FileIdentity, LocalFs, RealVolumeProvider, VolumeInstance, VolumeProvider,
};
use crate::filesystem::network::{NetworkError, NetworkRegistry};
use crate::filesystem::preview::LocalPreviewAccess;
use crate::filesystem::watch::{DirectoryWatch, WatchEvent};
use crate::handoff::{
    build_handoff_request, CancelReceipt, DispatchReceipt, FailureReason, HandoffContext,
    HandoffController, HandoffStage, QueryReceipt, RealHandoffFs, RequestId, SessionDispatch,
};
use crate::jobs::fs::RealJobFs;
use crate::jobs::{
    preflight, resolve_all, run_job, undo_job, CancelToken, ConflictChoice, Job, JobKind, JobPhase,
    JobRequest, UndoResult,
};
use crate::location::{self, LocalLocation, Location, NetworkLocation};
use crate::menu::{
    evaluate_drop, menu_for, ActionPermissions, DropFs, DropMenuModel, DropOption, MenuAction,
    MenuContext, MenuModel, MenuTrigger,
};
use crate::prefs::{FilePreferenceStore, Preferences, PreferencesController, ViewMode};
use crate::properties::{
    read_properties, read_volume_usage, FieldValue, PropertyRow, PropertySnapshot,
    RealMetadataSource, VolumeUsage,
};
use crate::sort::SortOrder;
use crate::trash::{TrashEntry, TrashItemResult, TrashService};

pub type SharedApp = Rc<RefCell<App>>;

type AppAction = Rc<dyn Fn(&mut App)>;
type AppSwitchAction = Rc<dyn Fn(&mut App, bool)>;
type AppFieldAction = Rc<dyn Fn(&mut App, String)>;

#[derive(Clone)]
pub enum ViewBinding {
    Activated(AppAction),
    Switch(AppSwitchAction),
    Field(AppFieldAction),
    Selection(AppFieldAction),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Browse,
    Trash,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemePreference {
    #[default]
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PresentationPreferences {
    pub theme: ThemePreference,
    pub high_contrast: bool,
    pub reduced_transparency: bool,
    pub no_compositing: bool,
    pub titlebar: SurfaceCapabilities,
    pub popup: SurfaceCapabilities,
    pub shadow: Capability,
    pub outer_rounding: Capability,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Capability {
    #[default]
    Unknown,
    Available,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SurfaceCapabilities {
    pub blur: Capability,
    pub material_contrast: Capability,
}

impl SurfaceCapabilities {
    pub const fn available() -> Self {
        Self {
            blur: Capability::Available,
            material_contrast: Capability::Available,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaterialSurface {
    Titlebar,
    Popup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MaterialState {
    pub selected: bool,
    pub present: bool,
    pub contrast_verified: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Presentation {
    pub theme: Theme,
    pub high_contrast: bool,
    pub titlebar_opaque: bool,
    pub popup_opaque: bool,
    pub no_shadow: bool,
    pub outer_square: bool,
    pub titlebar_material: bool,
    pub popup_material: bool,
}

impl PresentationPreferences {
    pub fn resolve(self) -> Presentation {
        let high_contrast = self.high_contrast;
        let theme = if high_contrast {
            Theme::HighContrast
        } else {
            match self.theme {
                ThemePreference::Light => Theme::Light,
                ThemePreference::Dark => Theme::Dark,
            }
        };
        let forced_opaque = high_contrast || self.reduced_transparency || self.no_compositing;
        let titlebar_opaque = forced_opaque
            || self.titlebar.blur == Capability::Unavailable
            || self.titlebar.material_contrast == Capability::Unavailable;
        let popup_opaque = forced_opaque
            || self.popup.blur == Capability::Unavailable
            || self.popup.material_contrast == Capability::Unavailable;
        let no_shadow = forced_opaque || self.shadow == Capability::Unavailable;
        let outer_square = self.outer_rounding == Capability::Unavailable;
        // Unknown never enables material: both blur and contrast must be
        // readable and true, and no forced solid rule may apply.
        let titlebar_material = !titlebar_opaque
            && self.titlebar.blur == Capability::Available
            && self.titlebar.material_contrast == Capability::Available;
        let popup_material = !popup_opaque
            && self.popup.blur == Capability::Available
            && self.popup.material_contrast == Capability::Available;
        Presentation {
            theme,
            high_contrast,
            titlebar_opaque,
            popup_opaque,
            no_shadow,
            outer_square,
            titlebar_material,
            popup_material,
        }
    }

    /// Material acquisition is judged on the surface that actually renders.
    /// Unknown keeps an already-present material only while its contrast
    /// verification still applies, and never starts material from a solid
    /// baseline.
    pub fn resolve_material(self, surface: MaterialSurface, previous: MaterialState) -> bool {
        let capabilities = match surface {
            MaterialSurface::Titlebar => self.titlebar,
            MaterialSurface::Popup => self.popup,
        };
        let forced = self.high_contrast
            || self.reduced_transparency
            || self.no_compositing
            || capabilities.blur == Capability::Unavailable
            || capabilities.material_contrast == Capability::Unavailable;
        if forced {
            return false;
        }
        match (capabilities.blur, capabilities.material_contrast) {
            (Capability::Available, Capability::Available) => previous.selected,
            (Capability::Unknown, _) | (_, Capability::Unknown) => {
                previous.present && previous.contrast_verified
            }
            _ => false,
        }
    }
}

/// Raw desktop signals that affect the Files presentation layer.
///
/// Every field is optional so a host without that signal leaves the
/// preference at its neutral value instead of inventing one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DesktopObservationInputs {
    pub gsettings_color_scheme: Option<String>,
    pub gtk_color_scheme: Option<GtkColorScheme>,
    pub gtk_theme_name: Option<String>,
    pub prefer_dark_theme: Option<bool>,
    pub gsettings_high_contrast: Option<bool>,
    pub gtk_contrast: Option<GtkContrast>,
    pub gsettings_reduced_transparency: Option<bool>,
    pub composited: Option<bool>,
    pub blur_available: Option<bool>,
    pub shadow_available: Option<bool>,
    pub outer_rounding_available: Option<bool>,
    pub material_contrast_sufficient: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GtkColorScheme {
    Unsupported,
    Default,
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GtkContrast {
    Unsupported,
    NoPreference,
    More,
    Less,
}

/// Maps observed desktop signals to the shared presentation preferences.
pub fn observed_preferences(inputs: &DesktopObservationInputs) -> PresentationPreferences {
    let capability = |value: Option<bool>| match value {
        Some(true) => Capability::Available,
        Some(false) => Capability::Unavailable,
        None => Capability::Unknown,
    };
    let theme_name = inputs
        .gtk_theme_name
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    let high_contrast = inputs.gsettings_high_contrast.unwrap_or(false)
        || inputs.gtk_contrast == Some(GtkContrast::More)
        || theme_name_is_high_contrast(&theme_name);
    let dark = match inputs.gsettings_color_scheme.as_deref() {
        Some("prefer-dark") => true,
        Some("prefer-light") => false,
        _ => match inputs.gtk_color_scheme {
            Some(GtkColorScheme::Dark) => true,
            Some(GtkColorScheme::Light) => false,
            _ => inputs.prefer_dark_theme.unwrap_or(false) || theme_name.contains("dark"),
        },
    };
    PresentationPreferences {
        theme: if dark {
            ThemePreference::Dark
        } else {
            ThemePreference::Light
        },
        high_contrast,
        reduced_transparency: inputs.gsettings_reduced_transparency.unwrap_or(false),
        no_compositing: inputs.composited == Some(false),
        titlebar: SurfaceCapabilities {
            blur: capability(inputs.blur_available),
            material_contrast: capability(inputs.material_contrast_sufficient),
        },
        popup: SurfaceCapabilities {
            blur: capability(inputs.blur_available),
            material_contrast: capability(inputs.material_contrast_sufficient),
        },
        shadow: capability(inputs.shadow_available),
        outer_rounding: capability(inputs.outer_rounding_available),
    }
}

/// Keeps the host's GTK settings, GNOME GSettings and GDK display objects
/// alive so their change notifications can reach the active Files window.
pub struct DesktopObserver {
    interface: Option<gio::Settings>,
    a11y: Option<gio::Settings>,
    settings: Option<gtk4::Settings>,
    display: Option<gdk::Display>,
    gtk_palette: RefCell<GtkPaletteState>,
}

const HIGH_CONTRAST_GTK_THEME: &str = "HighContrast";

// GTK's HighContrast system palette. Only installed when the host cannot
// resolve its own high-contrast Highlight/HighlightText roles.
const HIGH_CONTRAST_FALLBACK_CSS: &str = "\
@define-color theme_bg_color #FDFDFC;
@define-color theme_base_color #FFFFFF;
@define-color theme_fg_color #272C2E;
@define-color theme_selected_bg_color #1B6ACB;
@define-color theme_selected_fg_color #FFFFFF;
";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PropertyState {
    Absent,
    PresentUnwritable,
    PresentWritable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HighContrastOutcome {
    NotNeeded,
    HostAlreadyHighContrast,
    SystemContrastProperty,
    SystemThemeName,
    NamedColorFallback,
    Unresolved,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedPaletteColors {
    pub frame: String,
    pub base: String,
    pub text: String,
    pub selected_bg: String,
    pub selected_fg: String,
}

impl ResolvedPaletteColors {
    fn meets_high_contrast(&self) -> bool {
        contrast_ratio(&self.selected_fg, &self.selected_bg) >= 4.5
            && contrast_ratio(&self.text, &self.base) >= 4.5
            && contrast_ratio(&self.text, &self.frame) >= 4.5
            && contrast_ratio(&self.selected_bg, &self.base) >= 3.0
    }
}

pub(crate) trait PaletteEnvironment {
    fn contrast_property(&self) -> PropertyState;
    fn theme_name_property(&self) -> PropertyState;
    fn read_contrast(&self) -> Option<i32>;
    fn read_theme_name(&self) -> Option<String>;
    fn write_contrast(&mut self, raw: i32);
    fn write_theme_name(&mut self, name: &str);
    fn reset_contrast(&mut self);
    fn reset_theme_name(&mut self);
    fn resolve_palette(&mut self) -> Option<ResolvedPaletteColors>;
    fn install_named_color_fallback(&mut self, state: &mut GtkPaletteState) -> bool;
    fn remove_named_color_fallback(&mut self, state: &mut GtkPaletteState);
}

pub(crate) struct GtkPaletteEnvironment<'a> {
    settings: &'a gtk4::Settings,
    display: Option<gdk::Display>,
}

impl<'a> GtkPaletteEnvironment<'a> {
    pub(crate) fn new(settings: &'a gtk4::Settings) -> Self {
        Self {
            settings,
            display: gdk::Display::default(),
        }
    }
}

impl PaletteEnvironment for GtkPaletteEnvironment<'_> {
    fn contrast_property(&self) -> PropertyState {
        gtk_property_state(self.settings, "gtk-interface-contrast")
    }

    fn theme_name_property(&self) -> PropertyState {
        gtk_property_state(self.settings, "gtk-theme-name")
    }

    fn read_contrast(&self) -> Option<i32> {
        gtk_enum_property(self.settings, "gtk-interface-contrast")
    }

    fn read_theme_name(&self) -> Option<String> {
        gtk_string_property(self.settings, "gtk-theme-name")
    }

    fn write_contrast(&mut self, raw: i32) {
        set_gtk_enum_property(self.settings, "gtk-interface-contrast", raw);
    }

    fn write_theme_name(&mut self, name: &str) {
        self.settings.set_property("gtk-theme-name", name);
    }

    fn reset_contrast(&mut self) {
        self.settings.reset_property("gtk-interface-contrast");
    }

    fn reset_theme_name(&mut self) {
        self.settings.reset_property("gtk-theme-name");
    }

    fn resolve_palette(&mut self) -> Option<ResolvedPaletteColors> {
        let probe = gtk4::Box::new(Orientation::Vertical, 0);
        let context = probe.style_context();
        let lookup = |role: &str| {
            context.lookup_color(role).map(|color| {
                format!(
                    "#{:02X}{:02X}{:02X}",
                    (color.red() * 255.0).round() as u8,
                    (color.green() * 255.0).round() as u8,
                    (color.blue() * 255.0).round() as u8
                )
            })
        };
        Some(ResolvedPaletteColors {
            frame: lookup("theme_bg_color")?,
            base: lookup("theme_base_color")?,
            text: lookup("theme_fg_color")?,
            selected_bg: lookup("theme_selected_bg_color")?,
            selected_fg: lookup("theme_selected_fg_color")?,
        })
    }

    fn install_named_color_fallback(&mut self, state: &mut GtkPaletteState) -> bool {
        let Some(display) = self.display.as_ref() else {
            return false;
        };
        if state.fallback_provider.is_none() {
            let provider = gtk4::CssProvider::new();
            provider.load_from_data(HIGH_CONTRAST_FALLBACK_CSS);
            state.fallback_provider = Some(provider);
        }
        if !state.fallback_active {
            let Some(provider) = state.fallback_provider.as_ref() else {
                return false;
            };
            gtk4::style_context_add_provider_for_display(
                display,
                provider,
                gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION + 2,
            );
            state.fallback_active = true;
        }
        true
    }

    fn remove_named_color_fallback(&mut self, state: &mut GtkPaletteState) {
        if !state.fallback_active {
            return;
        }
        let Some(provider) = state.fallback_provider.as_ref() else {
            state.fallback_active = false;
            return;
        };
        if let Some(display) = self.display.as_ref() {
            gtk4::style_context_remove_provider_for_display(display, provider);
        }
        state.fallback_active = false;
    }
}

/// Host GTK palette values are tracked separately from the temporary
/// high-contrast palette this app requests, so reading GTK back after our own
/// write does not look like an external high-contrast preference.
#[derive(Default)]
pub(crate) struct GtkPaletteState {
    host_theme_name: Option<String>,
    host_contrast: Option<i32>,
    applied_contrast: Option<i32>,
    applied_theme_name: Option<String>,
    fallback_provider: Option<gtk4::CssProvider>,
    fallback_active: bool,
}

impl GtkPaletteState {
    pub(crate) fn read(settings: Option<&gtk4::Settings>) -> Self {
        let Some(settings) = settings else {
            return Self::default();
        };
        Self {
            host_theme_name: gtk_string_property(settings, "gtk-theme-name"),
            host_contrast: gtk_enum_property(settings, "gtk-interface-contrast"),
            ..Self::default()
        }
    }
}

impl DesktopObserver {
    fn new() -> Option<Self> {
        let display = gdk::Display::default();
        let settings = gtk4::Settings::default();
        if display.is_none() && settings.is_none() {
            return None;
        }
        let a11y = open_gsettings("org.gnome.desktop.a11y.interface", "high-contrast");
        let gtk_palette = RefCell::new(GtkPaletteState::read(settings.as_ref()));
        Some(Self {
            interface: open_gsettings("org.gnome.desktop.interface", "color-scheme"),
            a11y,
            settings,
            display,
            gtk_palette,
        })
    }

    pub fn observe(&self) -> PresentationPreferences {
        let preferences = observed_preferences(&self.inputs());
        if let Some(settings) = &self.settings {
            let mut state = self.gtk_palette.borrow_mut();
            let _ = sync_gtk_high_contrast_palette(settings, &mut state, preferences.high_contrast);
        }
        preferences
    }

    fn inputs(&self) -> DesktopObservationInputs {
        if let Some(settings) = &self.settings {
            let mut state = self.gtk_palette.borrow_mut();
            if state.applied_theme_name.is_none() {
                state.host_theme_name = gtk_string_property(settings, "gtk-theme-name");
            }
            if state.applied_contrast.is_none() {
                state.host_contrast = gtk_enum_property(settings, "gtk-interface-contrast");
            }
        }
        let gtk_palette = self.gtk_palette.borrow();
        DesktopObservationInputs {
            gsettings_color_scheme: self
                .interface
                .as_ref()
                .map(|settings| settings.string("color-scheme").to_string()),
            gtk_color_scheme: self.settings.as_ref().and_then(gtk_color_scheme_property),
            gtk_theme_name: gtk_palette.host_theme_name.clone(),
            prefer_dark_theme: self.settings.as_ref().and_then(|settings| {
                gtk_bool_property(settings, "gtk-application-prefer-dark-theme")
            }),
            gsettings_high_contrast: self
                .a11y
                .as_ref()
                .map(|settings| settings.boolean("high-contrast")),
            gtk_contrast: gtk_palette.host_contrast.map(contrast_from_raw),
            gsettings_reduced_transparency: self.a11y.as_ref().and_then(|settings| {
                let schema = settings.settings_schema()?;
                schema
                    .has_key("reduced-transparency")
                    .then(|| settings.boolean("reduced-transparency"))
            }),
            composited: self.display.as_ref().map(|display| display.is_composited()),
            blur_available: None,
            shadow_available: None,
            outer_rounding_available: None,
            material_contrast_sufficient: None,
        }
    }

    fn connect_signals(self: &Rc<Self>, shared: &SharedApp) {
        let weak = Rc::downgrade(shared);
        if let Some(settings) = &self.settings {
            if settings
                .find_property("gtk-interface-color-scheme")
                .is_some()
            {
                let refresh = weak.clone();
                settings.connect_notify_local(Some("gtk-interface-color-scheme"), move |_, _| {
                    schedule_desktop_refresh(refresh.clone())
                });
            }
            if settings.find_property("gtk-interface-contrast").is_some() {
                let refresh = weak.clone();
                let observer = Rc::downgrade(self);
                settings.connect_notify_local(
                    Some("gtk-interface-contrast"),
                    move |settings, _| {
                        let changed = match observer.upgrade() {
                            Some(observer) => observer.record_gtk_contrast(settings),
                            None => true,
                        };
                        if changed {
                            schedule_desktop_refresh(refresh.clone());
                        }
                    },
                );
            }
            let refresh = weak.clone();
            let observer = Rc::downgrade(self);
            settings.connect_notify_local(Some("gtk-theme-name"), move |settings, _| {
                let changed = match observer.upgrade() {
                    Some(observer) => observer.record_gtk_theme_name(settings),
                    None => true,
                };
                if changed {
                    schedule_desktop_refresh(refresh.clone());
                }
            });
            let refresh = weak.clone();
            settings
                .connect_notify_local(Some("gtk-application-prefer-dark-theme"), move |_, _| {
                    schedule_desktop_refresh(refresh.clone())
                });
        }
        if let Some(interface) = &self.interface {
            let refresh = weak.clone();
            interface.connect_changed(Some("color-scheme"), move |_, _| {
                schedule_desktop_refresh(refresh.clone())
            });
        }
        if let Some(a11y) = &self.a11y {
            let schema = a11y.settings_schema();
            let keys: Vec<&str> = ["high-contrast", "reduced-transparency"]
                .into_iter()
                .filter(|key| schema.as_ref().is_some_and(|schema| schema.has_key(key)))
                .collect();
            for key in keys {
                let refresh = weak.clone();
                a11y.connect_changed(Some(key), move |_, _| {
                    schedule_desktop_refresh(refresh.clone())
                });
            }
        }
        if let Some(display) = &self.display {
            let refresh = weak.clone();
            display.connect_notify_local(Some("composited"), move |_, _| {
                schedule_desktop_refresh(refresh.clone())
            });
        }
    }

    fn record_gtk_contrast(&self, settings: &gtk4::Settings) -> bool {
        let current = gtk_enum_property(settings, "gtk-interface-contrast");
        let Ok(mut state) = self.gtk_palette.try_borrow_mut() else {
            return false;
        };
        if matches!(
            &state.applied_contrast,
            Some(applied) if current == Some(*applied)
        ) {
            return false;
        }
        state.host_contrast = current;
        true
    }

    fn record_gtk_theme_name(&self, settings: &gtk4::Settings) -> bool {
        let current = gtk_string_property(settings, "gtk-theme-name");
        let Ok(mut state) = self.gtk_palette.try_borrow_mut() else {
            return false;
        };
        if matches!(
            &state.applied_theme_name,
            Some(applied) if current.as_deref() == Some(applied.as_str())
        ) {
            return false;
        }
        state.host_theme_name = current;
        true
    }
}

/// Requests the high-contrast system palette when the desktop asks for high
/// contrast, verifies the colors GTK actually resolves, and falls back to an
/// explicit HighContrast named-color set when the host drops or ignores the
/// system writes. The high-contrast CSS keeps referencing the system roles;
/// withdrawing the preference releases Files's application-level overrides so
/// the host palette can take effect again.
pub(crate) fn sync_gtk_high_contrast_palette(
    settings: &gtk4::Settings,
    state: &mut GtkPaletteState,
    high_contrast: bool,
) -> HighContrastOutcome {
    let mut env = GtkPaletteEnvironment::new(settings);
    sync_high_contrast_palette(&mut env, state, high_contrast)
}

pub(crate) fn sync_high_contrast_palette<E: PaletteEnvironment>(
    env: &mut E,
    state: &mut GtkPaletteState,
    high_contrast: bool,
) -> HighContrastOutcome {
    if !high_contrast {
        env.remove_named_color_fallback(state);
        restore_system_override(env, state);
        return HighContrastOutcome::NotNeeded;
    }
    reconcile_applied_overrides(env, state);
    // Verify the host palette, not the fallback provider installed by an
    // earlier pass, so a previous fallback cannot mask a broken system role.
    env.remove_named_color_fallback(state);

    let host_is_high_contrast = state.host_contrast.map(contrast_from_raw)
        == Some(GtkContrast::More)
        || state
            .host_theme_name
            .as_deref()
            .is_some_and(theme_name_is_high_contrast);
    let mut outcome = if host_is_high_contrast {
        HighContrastOutcome::HostAlreadyHighContrast
    } else if state.applied_theme_name.is_some() {
        HighContrastOutcome::SystemThemeName
    } else if state.applied_contrast.is_some() {
        HighContrastOutcome::SystemContrastProperty
    } else {
        HighContrastOutcome::Unresolved
    };
    let mut verified = env
        .resolve_palette()
        .is_some_and(|colors| colors.meets_high_contrast());

    if !verified
        && !host_is_high_contrast
        && state.applied_contrast.is_none()
        && env.contrast_property() == PropertyState::PresentWritable
    {
        let applied = gtk_contrast_raw(GtkContrast::More);
        env.write_contrast(applied);
        state.applied_contrast = Some(applied);
        verified = env
            .resolve_palette()
            .is_some_and(|colors| colors.meets_high_contrast());
        if verified {
            outcome = HighContrastOutcome::SystemContrastProperty;
        }
    }

    if !verified
        && !host_is_high_contrast
        && state.applied_theme_name.is_none()
        && state.host_theme_name.is_some()
        && env.theme_name_property() == PropertyState::PresentWritable
    {
        env.write_theme_name(HIGH_CONTRAST_GTK_THEME);
        state.applied_theme_name = Some(HIGH_CONTRAST_GTK_THEME.to_string());
        verified = env
            .resolve_palette()
            .is_some_and(|colors| colors.meets_high_contrast());
        if verified {
            outcome = HighContrastOutcome::SystemThemeName;
        }
    }

    if verified {
        return outcome;
    }

    env.install_named_color_fallback(state);
    if env
        .resolve_palette()
        .is_some_and(|colors| colors.meets_high_contrast())
    {
        HighContrastOutcome::NamedColorFallback
    } else {
        HighContrastOutcome::Unresolved
    }
}

fn reconcile_applied_overrides<E: PaletteEnvironment>(env: &E, state: &mut GtkPaletteState) {
    if let Some(applied) = &state.applied_contrast {
        if env.read_contrast() != Some(*applied) {
            state.applied_contrast = None;
            state.host_contrast = env.read_contrast();
        }
    }
    if let Some(applied) = &state.applied_theme_name {
        if env.read_theme_name().as_deref() != Some(applied.as_str()) {
            state.applied_theme_name = None;
            state.host_theme_name = env.read_theme_name();
        }
    }
}

fn restore_system_override<E: PaletteEnvironment>(env: &mut E, state: &mut GtkPaletteState) {
    if state.applied_contrast.take().is_some() {
        env.reset_contrast();
    }
    if state.applied_theme_name.take().is_some() {
        env.reset_theme_name();
    }
}

fn contrast_ratio(foreground: &str, background: &str) -> f64 {
    let foreground = relative_luminance(foreground);
    let background = relative_luminance(background);
    (foreground.max(background) + 0.05) / (foreground.min(background) + 0.05)
}

fn relative_luminance(hex: &str) -> f64 {
    let hex = hex.trim_start_matches('#');
    let channel = |range: std::ops::Range<usize>| {
        let value = u8::from_str_radix(&hex[range], 16).unwrap_or(0) as f64 / 255.0;
        if value <= 0.03928 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(0..2) + 0.7152 * channel(2..4) + 0.0722 * channel(4..6)
}

fn open_gsettings(schema_id: &str, key: &str) -> Option<gio::Settings> {
    let source = gio::SettingsSchemaSource::default()?;
    let schema = source.lookup(schema_id, true)?;
    if !schema.has_key(key) {
        return None;
    }
    Some(gio::Settings::new_full(
        &schema,
        None::<&gio::SettingsBackend>,
        None::<&str>,
    ))
}

fn gtk_bool_property(settings: &gtk4::Settings, name: &str) -> Option<bool> {
    settings.find_property(name)?;
    settings.property_value(name).get::<bool>().ok()
}

fn gtk_string_property(settings: &gtk4::Settings, name: &str) -> Option<String> {
    settings.find_property(name)?;
    settings.property_value(name).get::<String>().ok()
}

fn gtk_enum_property(settings: &gtk4::Settings, name: &str) -> Option<i32> {
    settings.find_property(name)?;
    let value = settings.property_value(name);
    if !value.type_().is_a(glib::Type::ENUM) && value.type_() != glib::Type::I32 {
        return None;
    }
    if value.type_() == glib::Type::I32 {
        value.get::<i32>().ok()
    } else {
        Some(unsafe { glib::gobject_ffi::g_value_get_enum(value.to_glib_none().0) })
    }
}

#[cfg(test)]
fn gtk_enum_property_is_writable(settings: &gtk4::Settings, name: &str) -> bool {
    gtk_property_state(settings, name) == PropertyState::PresentWritable
}

fn gtk_property_state(settings: &gtk4::Settings, name: &str) -> PropertyState {
    match settings.find_property(name) {
        None => classify_property(false, false),
        Some(property) => {
            classify_property(true, property.flags().contains(glib::ParamFlags::WRITABLE))
        }
    }
}

fn classify_property(exists: bool, writable: bool) -> PropertyState {
    match (exists, writable) {
        (false, _) => PropertyState::Absent,
        (true, true) => PropertyState::PresentWritable,
        (true, false) => PropertyState::PresentUnwritable,
    }
}

fn set_gtk_enum_property(settings: &gtk4::Settings, name: &str, raw: i32) {
    let Some(property) = settings.find_property(name) else {
        return;
    };
    if !property.flags().contains(glib::ParamFlags::WRITABLE) {
        return;
    }
    let mut value = glib::Value::from_type(property.value_type());
    unsafe {
        glib::gobject_ffi::g_value_set_enum(value.to_glib_none_mut().0, raw);
    }
    settings.set_property_from_value(name, &value);
}

fn gtk_color_scheme_property(settings: &gtk4::Settings) -> Option<GtkColorScheme> {
    gtk_enum_property(settings, "gtk-interface-color-scheme").map(color_scheme_from_raw)
}

fn color_scheme_from_raw(raw: i32) -> GtkColorScheme {
    match raw {
        0 => GtkColorScheme::Unsupported,
        1 => GtkColorScheme::Default,
        2 => GtkColorScheme::Dark,
        3 => GtkColorScheme::Light,
        _ => GtkColorScheme::Default,
    }
}

fn gtk_contrast_property(settings: &gtk4::Settings) -> Option<GtkContrast> {
    gtk_enum_property(settings, "gtk-interface-contrast").map(contrast_from_raw)
}

fn contrast_from_raw(raw: i32) -> GtkContrast {
    match raw {
        0 => GtkContrast::Unsupported,
        1 => GtkContrast::NoPreference,
        2 => GtkContrast::More,
        3 => GtkContrast::Less,
        _ => GtkContrast::NoPreference,
    }
}

fn gtk_contrast_raw(value: GtkContrast) -> i32 {
    match value {
        GtkContrast::Unsupported => 0,
        GtkContrast::NoPreference => 1,
        GtkContrast::More => 2,
        GtkContrast::Less => 3,
    }
}

fn theme_name_is_high_contrast(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.contains("highcontrast") || name.contains("high contrast")
}

fn schedule_desktop_refresh(weak: Weak<RefCell<App>>) {
    glib::idle_add_local_once(move || {
        let Some(shared) = weak.upgrade() else {
            return;
        };
        let observer = {
            let app = shared.borrow();
            app.desktop_observer.clone()
        };
        let Some(observer) = observer else {
            return;
        };
        let preferences = observer.observe();
        let mut app = shared.borrow_mut();
        if app.state.presentation != preferences {
            app.set_presentation(preferences);
        }
    });
}

fn install_desktop_observer(shared: &SharedApp) -> Option<Rc<DesktopObserver>> {
    let observer = DesktopObserver::new().map(Rc::new)?;
    {
        let mut app = shared.borrow_mut();
        app.desktop_observer = Some(Rc::clone(&observer));
    }
    // A change that lands between the startup read and subscription would
    // otherwise leave the window on an outdated presentation until the next
    // unrelated signal.
    observer.connect_signals(shared);
    let preferences = observer.observe();
    shared.borrow_mut().set_presentation(preferences);
    Some(observer)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavTarget {
    Home,
    Volume,
    Network,
    Trash,
    Other,
}

#[derive(Debug, Clone)]
pub struct StatusMessage {
    pub title: String,
    pub body: String,
    pub severity: MessageSeverity,
}

#[derive(Debug, Clone)]
pub struct ClipboardState {
    pub sources: Vec<PathBuf>,
    pub cut: bool,
}

#[derive(Debug, Clone)]
pub struct TrashScope {
    pub volume: VolumeInstance,
    pub trash_dir: PathBuf,
}

#[derive(Debug, Clone)]
pub struct AddressEdit {
    pub text: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NetworkPanelState {
    pub address: String,
    pub error: Option<String>,
    pub loading: bool,
}

#[derive(Debug, Clone)]
pub enum PromptState {
    NewFolder {
        target_dir: PathBuf,
        name: String,
        error: Option<String>,
    },
    Rename {
        path: PathBuf,
        identity: Option<FileIdentity>,
        name: String,
        error: Option<String>,
    },
    EmptyTrash {
        scope_dir: PathBuf,
        entries: Vec<TrashEntry>,
    },
    Conflict {
        job_index: usize,
    },
    OpenWith {
        path: PathBuf,
    },
}

#[derive(Debug, Clone)]
pub struct DropMenuState {
    pub sources: Vec<PathBuf>,
    pub target_dir: PathBuf,
    pub model: DropMenuModel,
    pub source_bindings: Vec<PathBinding>,
    pub target_binding: PathBinding,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathBinding {
    pub path: PathBuf,
    pub identity: FileIdentity,
    pub volume: VolumeInstance,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuTarget {
    Entries {
        entries: Vec<Entry>,
        paste_into: Option<Entry>,
    },
    BlankDirectory {
        location: Location,
        binding: Option<PathBinding>,
    },
    NetworkBlank {
        location: Location,
    },
    Bookmark {
        index: usize,
        location: Location,
    },
    Trash {
        selected: Vec<TrashEntry>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextMenuState {
    pub trigger: MenuTrigger,
    pub model: MenuModel,
    pub target: MenuTarget,
    pub trigger_focus: Option<String>,
}

pub struct ActiveJobRun {
    pub job_index: usize,
    pub cancel: CancelToken,
    pub receiver: Receiver<Job>,
}

#[derive(Default)]
pub struct ActiveJobs {
    runs: Vec<ActiveJobRun>,
}

pub struct JobPollResult {
    pub changed: bool,
    pub finished_indices: Vec<usize>,
}

impl ActiveJobs {
    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    pub(crate) fn runs(&self) -> &[ActiveJobRun] {
        &self.runs
    }

    pub fn contains_job(&self, index: usize) -> bool {
        self.runs.iter().any(|run| run.job_index == index)
    }

    pub fn push(&mut self, run: ActiveJobRun) {
        if !self.contains_job(run.job_index) {
            self.runs.push(run);
        }
    }

    pub fn cancel_job(&mut self, index: usize) {
        for run in &self.runs {
            if run.job_index == index {
                run.cancel.cancel();
            }
        }
    }

    pub fn cancel_all(&mut self) {
        for run in &self.runs {
            run.cancel.cancel();
        }
    }

    pub fn poll(&mut self, jobs: &mut [Job]) -> JobPollResult {
        let mut changed = false;
        let mut finished_indices = Vec::new();
        let mut remaining = Vec::new();
        for run in self.runs.drain(..) {
            let mut disconnected = false;
            loop {
                match run.receiver.try_recv() {
                    Ok(snapshot) => {
                        if let Some(slot) = jobs.get_mut(run.job_index) {
                            *slot = snapshot;
                            changed = true;
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
            if disconnected {
                finished_indices.push(run.job_index);
            } else {
                remaining.push(run);
            }
        }
        self.runs = remaining;
        JobPollResult {
            changed,
            finished_indices,
        }
    }
}

#[derive(Clone)]
pub struct WindowUi {
    pub root: GtkBox,
    pub titlebar_heading: GtkBox,
    pub titlebar_title: Label,
    pub title: GtkBox,
    pub nav_row: GtkBox,
    pub path_bar: GtkBox,
    pub search_bar: GtkBox,
    pub command_bar: GtkBox,
    pub body: GtkBox,
    pub sidebar: GtkBox,
    pub center: GtkBox,
    pub properties: GtkBox,
    pub feedback: GtkBox,
    pub handoff_bar: GtkBox,
    pub status_bar: GtkBox,
}

pub struct AppState {
    pub user_id: String,
    pub home: PathBuf,
    pub mode: Mode,
    pub prefs: PreferencesController<FilePreferenceStore>,
    pub bookmarks: BookmarkController<FileBookmarkStore>,
    pub browse: BrowseState,
    pub volume: Option<VolumeInstance>,
    pub volume_usage: Option<VolumeUsage>,
    pub network: NetworkRegistry,
    pub network_panel: Option<NetworkPanelState>,
    pub preview: LocalPreviewAccess,
    pub trash: TrashService,
    pub trash_scope: Option<TrashScope>,
    pub trash_entries: Vec<TrashEntry>,
    pub trash_selected: BTreeSet<String>,
    pub jobs: Vec<Job>,
    pub next_job_id: u64,
    pub active_jobs: ActiveJobs,
    pub closing: bool,
    pub clipboard: Option<ClipboardState>,
    pub editing_address: Option<AddressEdit>,
    pub context_menu: Option<ContextMenuState>,
    pub prompt: Option<PromptState>,
    pub open_with_apps: Vec<gtk4::gio::AppInfo>,
    pub drop_menu: Option<DropMenuState>,
    pub properties: Option<Result<PropertySnapshot, String>>,
    pub property_target: Option<PathBuf>,
    pub handoff: HandoffController,
    pub handoff_session: Box<dyn SessionDispatch>,
    pub handoff_context: Option<HandoffContext>,
    pub handoff_visible: bool,
    pub request_counter: u64,
    pub message: Option<StatusMessage>,
    pub narrow: bool,
    pub show_sidebar: bool,
    pub show_properties: bool,
    pub show_jobs: bool,
    pub sort_popover_open: bool,
    pub more_paths_open: bool,
    pub watch: DirectoryWatch,
    pub volume_provider: Box<dyn VolumeProvider>,
    pub presentation: PresentationPreferences,
}

pub struct App {
    pub state: AppState,
    pub window: ApplicationWindow,
    pub ui: WindowUi,
    pub bindings: HashMap<String, ViewBinding>,
    pub bar_views: Vec<View>,
    pub body_views: Vec<View>,
    pub dialog_views: Vec<View>,
    pub dialog_window: Option<gtk4::Window>,
    pub dialog_kind: Option<String>,
    pub fixture_window: Option<gtk4::Window>,
    pub jobs_window: Option<gtk4::Window>,
    pub context_popover: Option<gtk4::Popover>,
    pub auxiliary_popover: Option<gtk4::Popover>,
    pub menu_generation: u64,
    pub focus_after_render: Option<String>,
    pub exit_after_ms: Option<u64>,
    pub desktop_observer: Option<Rc<DesktopObserver>>,
    pub presentation_revision: i64,
}

#[derive(Clone)]
pub struct UiOptions {
    pub initial_path: Option<PathBuf>,
    pub width: i32,
    pub height: i32,
    pub config_root: Option<PathBuf>,
    pub user_id: Option<String>,
    pub home: Option<PathBuf>,
    pub demo: Option<String>,
    pub exit_after_ms: Option<u64>,
    pub self_check: bool,
    pub observe_desktop: bool,
    pub presentation: PresentationPreferences,
}

impl Default for UiOptions {
    fn default() -> Self {
        Self {
            initial_path: None,
            width: 1120,
            height: 700,
            config_root: None,
            user_id: None,
            home: None,
            demo: None,
            exit_after_ms: None,
            self_check: false,
            observe_desktop: true,
            presentation: PresentationPreferences::default(),
        }
    }
}

struct UnavailableSession;

impl SessionDispatch for UnavailableSession {
    fn dispatch(&self, _request: &crate::handoff::HandoffRequest) -> DispatchReceipt {
        DispatchReceipt::Failed(FailureReason::CannotOpenInSession)
    }

    fn cancel(&self, _request_id: &RequestId) -> CancelReceipt {
        CancelReceipt::Unknown
    }

    fn query(&self, _request_id: &RequestId) -> QueryReceipt {
        QueryReceipt::NoReceipt
    }
}

struct DisplayDropFs;

impl DropFs for DisplayDropFs {
    fn is_directory(&self, path: &Path) -> bool {
        LocalFs::is_directory(path)
    }
    fn can_write_dir(&self, path: &Path) -> bool {
        LocalFs::can_write_dir(path)
    }
    fn can_read(&self, path: &Path) -> bool {
        if LocalFs::is_directory(path) {
            LocalFs::can_read_dir(path)
        } else {
            LocalFs::can_read_file(path)
        }
    }
    fn can_remove(&self, path: &Path) -> bool {
        LocalFs::can_remove_entry(path)
    }
}

pub fn accessibility() -> AccessibilityPreferences {
    AccessibilityPreferences {
        reduced_motion: false,
    }
}

impl AppState {
    fn new(options: &UiOptions) -> Self {
        let home = options
            .home
            .clone()
            .or_else(|| std::env::var("HOME").ok().map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("/"));
        let user_id = options
            .user_id
            .clone()
            .or_else(|| std::env::var("USER").ok())
            .unwrap_or_else(|| "user".to_string());
        let config_root = options
            .config_root
            .clone()
            .unwrap_or_else(crate::prefs::default_config_root);
        let prefs = PreferencesController::load(
            FilePreferenceStore::new(config_root.clone()),
            user_id.clone(),
        );
        let bookmarks =
            BookmarkController::load(FileBookmarkStore::new(config_root), user_id.clone());
        let initial = options.initial_path.clone().unwrap_or_else(|| home.clone());
        let browse = BrowseState::new(
            Location::Local(LocalLocation::new(initial.clone())),
            prefs.preferences(),
        );
        let volume = LocalFs::volume_instance(&home);
        let trash = TrashService::for_home(&home);
        let narrow = options.width < 640;
        Self {
            user_id: user_id.clone(),
            home,
            mode: Mode::Browse,
            prefs,
            bookmarks,
            browse,
            volume,
            volume_usage: None,
            network: NetworkRegistry::new(),
            network_panel: None,
            preview: LocalPreviewAccess::default(),
            trash,
            trash_scope: None,
            trash_entries: Vec::new(),
            trash_selected: BTreeSet::new(),
            jobs: Vec::new(),
            next_job_id: 1,
            active_jobs: ActiveJobs::default(),
            closing: false,
            clipboard: None,
            editing_address: None,
            context_menu: None,
            prompt: None,
            open_with_apps: Vec::new(),
            drop_menu: None,
            properties: None,
            property_target: None,
            handoff: HandoffController::new(),
            handoff_session: Box::new(UnavailableSession),
            handoff_context: None,
            handoff_visible: false,
            request_counter: 0,
            message: None,
            narrow,
            show_sidebar: false,
            show_properties: false,
            show_jobs: false,
            sort_popover_open: false,
            more_paths_open: false,
            watch: DirectoryWatch::new(),
            volume_provider: Box::new(RealVolumeProvider),
            presentation: options.presentation,
        }
    }
}

impl App {
    pub fn presentation(&self) -> Presentation {
        self.state.presentation.resolve()
    }

    pub fn display_tokens(&self) -> DisplayTokens {
        DisplayTokens {
            theme: self.presentation().theme,
        }
    }

    pub fn set_presentation(&mut self, presentation: PresentationPreferences) {
        self.state.presentation = presentation;
        self.apply_presentation_classes();
        self.sync_presentation_views();
    }

    fn sync_presentation_views(&mut self) {
        self.presentation_revision += 1;
        let revision = self.presentation_revision;
        let tokens = self.display_tokens();
        let accessibility = accessibility();
        let labels = crate::locale::switch_state_labels();
        for view in self
            .bar_views
            .iter_mut()
            .chain(self.body_views.iter_mut())
            .chain(self.dialog_views.iter_mut())
        {
            let model = view.model();
            let tokens = tokens.clone();
            let accessibility = accessibility.clone();
            let labels = labels.clone();
            match model {
                luwe_sdk_controls::ControlModel::Switch(switch) => {
                    let _ = view.update_switch(switch, tokens, accessibility, revision, labels);
                }
                other => {
                    let _ = view.update(other, tokens, accessibility, revision);
                }
            }
        }
    }

    pub fn apply_presentation_classes(&self) {
        let resolved = self.presentation();
        theme::apply_window_presentation(&self.window, resolved);
        theme::apply_widget_presentation(&self.ui.root, resolved);
        if let Some(window) = &self.dialog_window {
            theme::apply_window_presentation(window, resolved);
        }
        if let Some(window) = &self.fixture_window {
            theme::apply_window_presentation(window, resolved);
        }
        if let Some(popover) = &self.context_popover {
            theme::apply_popover_presentation(popover, resolved);
        }
        if let Some(popover) = &self.auxiliary_popover {
            theme::apply_popover_presentation(popover, resolved);
        }
    }

    pub fn window_title(&self) -> String {
        let name = self
            .state
            .browse
            .location()
            .display_name(Some(&self.state.home));
        if self.state.mode == Mode::Trash {
            "回收站 — 文件".to_string()
        } else {
            format!("{name} — 文件")
        }
    }

    pub fn nav_target(&self) -> NavTarget {
        if self.state.mode == Mode::Trash {
            return NavTarget::Trash;
        }
        match self.state.browse.location() {
            Location::Network(_) => NavTarget::Network,
            Location::Local(local) => {
                if local.path == self.state.home {
                    NavTarget::Home
                } else if self
                    .state
                    .volume
                    .as_ref()
                    .is_some_and(|volume| volume.mount_point == local.path)
                {
                    NavTarget::Volume
                } else {
                    NavTarget::Other
                }
            }
            Location::DocumentGrant(_) => NavTarget::Other,
        }
    }

    pub fn set_message(&mut self, title: &str, body: impl Into<String>, severity: MessageSeverity) {
        self.state.message = Some(StatusMessage {
            title: title.to_string(),
            body: body.into(),
            severity,
        });
    }

    pub fn clear_message(&mut self) {
        self.state.message = None;
    }

    fn current_location(&self) -> Location {
        self.state.browse.location().clone()
    }

    fn current_local_dir(&self) -> Option<PathBuf> {
        self.current_location()
            .local_path()
            .map(|path| path.to_path_buf())
    }

    fn current_volume(&self) -> Option<VolumeInstance> {
        self.current_local_dir()
            .and_then(|path| self.state.volume_provider.volume_instance(&path))
            .or_else(|| self.state.volume.clone())
    }

    fn trash_volume(&self) -> Option<VolumeInstance> {
        self.current_volume()
            .or_else(|| self.state.volume_provider.volume_instance(&self.state.home))
    }

    pub fn load_current_directory(&mut self) {
        let generation = self.state.browse.generation();
        let location = self.current_location();
        let (result, usage) = match &location {
            Location::Local(local) => {
                let listing = LocalFs::list_dir(&local.path).map(|entries| {
                    let usage = read_volume_usage(&local.path);
                    let volume = self.state.volume_provider.volume_instance(&local.path);
                    (entries, Some(usage), volume)
                });
                match listing {
                    Ok((entries, usage, volume)) => {
                        self.state.volume = volume;
                        (
                            Ok(DirectorySnapshot {
                                location: location.clone(),
                                entries,
                                volume: usage.clone(),
                            }),
                            usage,
                        )
                    }
                    Err(reason) => (Err(reason), None),
                }
            }
            Location::Network(network) => {
                let result = self
                    .state
                    .network
                    .open(&network.uri)
                    .map(|entries| DirectorySnapshot {
                        location: location.clone(),
                        entries,
                        volume: None,
                    })
                    .map_err(map_network_error);
                (result, None)
            }
            Location::DocumentGrant(document) => (
                Err(UnavailableReason::PermissionDenied(format!(
                    "{} 仅有临时文档访问权，不能作为目录浏览",
                    document.display
                ))),
                None,
            ),
        };
        self.state.volume_usage = usage;
        self.state
            .browse
            .apply_result(generation, &location, result);
        self.state.watch = DirectoryWatch::new();
        if let Some(path) = location.local_path() {
            let _ = self.state.watch.observe(path);
        }
        self.refresh_properties_if_open();
    }

    pub fn navigate(&mut self, location: Location, record_history: bool) {
        self.state.mode = Mode::Browse;
        self.state.show_sidebar = false;
        self.state.network_panel = None;
        self.state.context_menu = None;
        self.state.sort_popover_open = false;
        self.state.more_paths_open = false;
        self.state.editing_address = None;
        self.state.properties = None;
        self.state.property_target = None;
        self.state.trash_selected.clear();
        self.state.trash_scope = None;
        self.state.browse.begin_navigation(location, record_history);
        self.load_current_directory();
        self.focus_after_render = Some("directory-title".to_string());
    }

    pub fn navigate_home(&mut self) {
        let home = self.state.home.clone();
        self.navigate(Location::Local(LocalLocation::new(home)), true);
    }

    pub fn navigate_volume(&mut self) {
        if let Some(volume) = self.state.volume.clone() {
            self.navigate(
                Location::Local(LocalLocation::new(volume.mount_point)),
                true,
            );
        }
    }

    pub fn enter_trash(&mut self) {
        let scope_volume = self.trash_volume();
        self.state.mode = Mode::Trash;
        self.state.show_sidebar = false;
        self.state.network_panel = None;
        self.state.context_menu = None;
        self.state.sort_popover_open = false;
        self.state.more_paths_open = false;
        self.state.editing_address = None;
        self.state.volume_usage = None;
        self.state.browse.selection_mut().clear();
        self.state.trash_selected.clear();
        self.state.properties = None;
        self.state.property_target = None;
        self.state.trash_scope = None;
        match scope_volume {
            Some(volume) => match self.state.trash.is_available_for(&volume) {
                Ok(trash_dir) => {
                    self.state.trash_scope = Some(TrashScope { volume, trash_dir });
                    self.reload_trash();
                }
                Err(error) => {
                    self.state.trash_entries.clear();
                    self.state.trash_selected.clear();
                    self.set_message("无法读取回收站", error.reason(), MessageSeverity::Error);
                }
            },
            None => {
                self.state.trash_entries.clear();
                self.state.trash_selected.clear();
                self.set_message(
                    "无法读取回收站",
                    "当前没有可识别的本地卷",
                    MessageSeverity::Error,
                );
            }
        }
        self.focus_after_render = Some("directory-title".to_string());
    }

    fn reload_trash(&mut self) {
        let Some(scope) = self.state.trash_scope.clone() else {
            self.state.trash_entries.clear();
            self.state.trash_selected.clear();
            return;
        };
        match self.state.trash.list(&scope.trash_dir) {
            Ok(entries) => {
                self.state.trash_entries = entries;
                self.state.trash_selected.clear();
            }
            Err(error) => {
                self.state.trash_entries.clear();
                self.state.trash_selected.clear();
                self.set_message("无法读取回收站", error.reason(), MessageSeverity::Error);
            }
        }
    }

    pub fn open_network_panel(&mut self) {
        self.state.mode = Mode::Browse;
        self.state.show_sidebar = false;
        self.state.context_menu = None;
        self.state.sort_popover_open = false;
        self.state.more_paths_open = false;
        self.state.editing_address = None;
        self.state.browse.selection_mut().clear();
        self.state.properties = None;
        self.state.property_target = None;
        self.state.network_panel = Some(NetworkPanelState {
            address: String::new(),
            error: None,
            loading: false,
        });
        self.focus_after_render = Some("network-entry".to_string());
    }

    fn open_network_location(&mut self, uri: crate::location::NetworkUri) -> Result<(), String> {
        let entries = self
            .state
            .network
            .open(&uri)
            .map_err(|error| format!("{}：{}", error.title(), error.detail()))?;
        let location = Location::Network(NetworkLocation { uri });
        self.state.mode = Mode::Browse;
        self.state.browse.begin_navigation(location.clone(), true);
        let generation = self.state.browse.generation();
        self.state.browse.apply_result(
            generation,
            &location,
            Ok(DirectorySnapshot {
                location: location.clone(),
                entries,
                volume: None,
            }),
        );
        self.state.network_panel = None;
        self.state.volume = None;
        self.state.volume_usage = None;
        self.state.properties = None;
        self.state.property_target = None;
        self.state.watch = DirectoryWatch::new();
        Ok(())
    }

    pub fn visit_network_address(&mut self, address: &str) {
        let parsed = match location::parse_address(address) {
            Ok(location::AddressTarget::Network(uri)) => uri,
            Ok(location::AddressTarget::Local(path)) => {
                if let Some(panel) = &mut self.state.network_panel {
                    panel.error = Some(format!(
                        "网络位置需要 smb:// 或 sftp:// 地址，本地路径请从地址栏打开：{}",
                        path.display()
                    ));
                }
                self.focus_after_render = Some("network-entry".to_string());
                return;
            }
            Err(error) => {
                if let Some(panel) = &mut self.state.network_panel {
                    panel.error = Some(error.reason());
                } else {
                    self.set_message("地址无效", error.reason(), MessageSeverity::Error);
                }
                self.focus_after_render = Some("network-entry".to_string());
                return;
            }
        };
        // Validate before replacing the current directory so a failed address
        // never clears or redirects the current view (C-124/C-127).
        match self.state.network.open(&parsed) {
            Ok(entries) => {
                let location = Location::Network(NetworkLocation { uri: parsed });
                // Start a navigation with the already fetched result.
                self.state.browse.begin_navigation(location.clone(), true);
                let generation = self.state.browse.generation();
                let snapshot = DirectorySnapshot {
                    location: location.clone(),
                    entries,
                    volume: None,
                };
                self.state
                    .browse
                    .apply_result(generation, &location, Ok(snapshot));
                self.state.network_panel = None;
                self.state.volume = None;
                self.state.volume_usage = None;
                self.state.properties = None;
                self.state.property_target = None;
                self.state.watch = DirectoryWatch::new();
            }
            Err(error) => {
                let detail = format!("{}：{}", error.title(), error.detail());
                if let Some(panel) = &mut self.state.network_panel {
                    panel.error = Some(detail);
                } else {
                    self.set_message("网络位置不可用", detail, MessageSeverity::Error);
                }
                self.focus_after_render = Some("network-entry".to_string());
            }
        }
    }

    pub fn back(&mut self) {
        let index = self.state.browse.history_index();
        if index == 0 {
            return;
        }
        let target = self.state.browse.history()[index - 1].clone();
        self.state.mode = Mode::Browse;
        self.state.network_panel = None;
        self.state.properties = None;
        self.state.property_target = None;
        self.state.browse.begin_navigation(target, false);
        self.state.browse.set_history_index(index - 1);
        self.load_current_directory();
    }

    pub fn forward(&mut self) {
        let index = self.state.browse.history_index();
        if index + 1 >= self.state.browse.history().len() {
            return;
        }
        let target = self.state.browse.history()[index + 1].clone();
        self.state.mode = Mode::Browse;
        self.state.network_panel = None;
        self.state.properties = None;
        self.state.property_target = None;
        self.state.browse.begin_navigation(target, false);
        self.state.browse.set_history_index(index + 1);
        self.load_current_directory();
    }

    pub fn refresh(&mut self) {
        if self.state.mode == Mode::Trash {
            self.reload_trash();
            return;
        }
        self.state.browse.begin_refresh();
        self.load_current_directory();
    }

    pub fn retry_current(&mut self) {
        self.refresh();
    }

    pub fn tick_watch(&mut self, jobs_active: bool) -> bool {
        if self.state.mode != Mode::Browse {
            return false;
        }
        match self.current_location() {
            Location::Local(local) => {
                let current_volume = self.state.volume_provider.volume_instance(&local.path);
                let volume_matches = match (&self.state.volume, &current_volume) {
                    (Some(bound), Some(current)) => {
                        bound.is_verifiable() && current.is_verifiable() && bound == current
                    }
                    _ => false,
                };
                let volume_verifiable = current_volume
                    .as_ref()
                    .is_some_and(VolumeInstance::is_verifiable);
                let readable = LocalFs::can_read_dir(&local.path);
                if self.state.browse.is_available() {
                    if !volume_matches || !readable {
                        let reason = if !volume_matches {
                            UnavailableReason::VolumeRemoved(format!(
                                "{} 所在卷已卸载或更换",
                                local.path.display()
                            ))
                        } else {
                            UnavailableReason::PermissionDenied(format!(
                                "没有读取 {} 的权限",
                                local.path.display()
                            ))
                        };
                        self.revoke_browse_actions(reason);
                        return true;
                    }
                } else if readable && volume_verifiable {
                    // Recovery always uses a fresh read so stale selection and
                    // actions from before the outage cannot return.
                    self.refresh();
                    return true;
                } else {
                    return false;
                }
                if jobs_active {
                    return false;
                }
                match self.state.watch.observe(&local.path) {
                    WatchEvent::Unchanged => false,
                    WatchEvent::Changed => {
                        self.refresh();
                        true
                    }
                    WatchEvent::Gap => {
                        self.state.browse.on_watch_gap();
                        self.refresh();
                        true
                    }
                }
            }
            Location::Network(network) => match self.state.network.open(&network.uri) {
                Ok(entries) => {
                    if !self.state.browse.is_available() {
                        self.apply_fresh_network_entries(entries);
                        return true;
                    }
                    if network_entry_fingerprint(self.state.browse.entries())
                        != network_entry_fingerprint(&entries)
                    {
                        self.apply_fresh_network_entries(entries);
                        return true;
                    }
                    false
                }
                Err(error) => {
                    if self.state.browse.is_available() {
                        self.revoke_browse_actions(map_network_error(error));
                        return true;
                    }
                    false
                }
            },
            Location::DocumentGrant(document) => {
                if self.state.browse.is_available() {
                    self.revoke_browse_actions(UnavailableReason::PermissionDenied(format!(
                        "{} 仅有临时文档访问权，不能作为目录浏览",
                        document.display
                    )));
                    return true;
                }
                false
            }
        }
    }

    fn revoke_browse_actions(&mut self, reason: UnavailableReason) {
        self.state.browse.mark_unavailable(reason);
        self.state.context_menu = None;
        self.state.drop_menu = None;
        self.state.properties = None;
        self.state.property_target = None;
    }

    fn apply_fresh_network_entries(&mut self, entries: Vec<Entry>) {
        let location = self.state.browse.location().clone();
        self.state.browse.begin_refresh();
        let generation = self.state.browse.generation();
        self.state.browse.apply_result(
            generation,
            &location,
            Ok(DirectorySnapshot {
                location: location.clone(),
                entries,
                volume: None,
            }),
        );
        self.state.volume = None;
        self.state.volume_usage = None;
        self.state.properties = None;
        self.state.property_target = None;
    }

    pub fn apply_preferences(&mut self, prefs: Preferences) {
        self.state.browse.apply_preferences(prefs);
        let saved = self.state.prefs.apply(prefs);
        if !saved {
            if let Some(error) = self.state.prefs.save_error().map(str::to_string) {
                self.set_message("偏好设置未保存", error, MessageSeverity::Warning);
            }
        } else if self
            .state
            .message
            .as_ref()
            .is_some_and(|message| message.title == "偏好设置未保存")
        {
            self.state.message = None;
        }
    }

    pub fn set_view_mode(&mut self, view: ViewMode) {
        let mut prefs = self.state.prefs.preferences();
        prefs.view = view;
        self.apply_preferences(prefs);
        self.focus_after_render = Some(format!("focus:action:action.view.{}", view_action(view)));
    }

    pub fn set_sort(&mut self, sort: SortOrder) {
        let mut prefs = self.state.prefs.preferences();
        prefs.sort = sort;
        self.apply_preferences(prefs);
    }

    pub fn set_hidden(&mut self, show_hidden: bool) {
        let mut prefs = self.state.prefs.preferences();
        prefs.show_hidden = show_hidden;
        self.apply_preferences(prefs);
    }

    pub fn set_query(&mut self, query: String) {
        self.state.browse.set_query(query);
        self.state.properties = None;
        self.state.property_target = None;
    }

    pub fn clear_query(&mut self) {
        self.state.browse.clear_query();
        self.focus_after_render = Some("search-entry".to_string());
    }

    pub fn select_single(&mut self, id: EntryId) {
        self.state.browse.selection_mut().select_single(id);
    }

    pub fn toggle_select(&mut self, id: EntryId) {
        self.state.browse.selection_mut().toggle(id);
    }

    pub fn focus_item(&mut self, id: EntryId) {
        self.state.browse.selection_mut().set_focus(Some(id));
    }

    pub fn open_entry_by_id(&mut self, id: &EntryId) {
        let Some(entry) = self
            .state
            .browse
            .entries()
            .iter()
            .find(|entry| &entry.id == id)
            .cloned()
        else {
            return;
        };
        self.open_entry(entry);
    }

    fn open_entry(&mut self, entry: Entry) {
        if entry.is_directory() {
            match self.current_location() {
                Location::Local(_) => {
                    self.navigate(Location::Local(LocalLocation::new(entry.path)), true);
                }
                Location::Network(network) => {
                    let child_uri =
                        format!("{}/{}", network.uri.raw.trim_end_matches('/'), entry.name);
                    if let Ok(uri) = location::parse_network_address(&child_uri) {
                        if let Err(error) = self.open_network_location(uri) {
                            self.set_message("无法打开网络目录", error, MessageSeverity::Error);
                        }
                    }
                }
                Location::DocumentGrant(_) => {}
            }
        } else {
            self.launch_default(&entry.path);
        }
    }

    fn launch_default(&mut self, path: &Path) {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        let (content_type, _) = gtk4::gio::content_type_guess(Some(name), None);
        let Some(app_info) = gtk4::gio::AppInfo::default_for_type(&content_type, false) else {
            self.set_message("无法打开", "没有找到可用的默认应用", MessageSeverity::Error);
            return;
        };
        let file = gtk4::gio::File::for_path(path);
        if let Err(error) = app_info.launch(&[file], None::<&gtk4::gio::AppLaunchContext>) {
            self.set_message(
                "无法打开",
                format!("启动应用失败：{error}"),
                MessageSeverity::Error,
            );
        }
    }

    pub fn open_with_apps_for_selected(&mut self) {
        let Some(entry) = self.selected_single_entry() else {
            return;
        };
        let entry = entry.clone();
        self.open_with_apps_for(&entry);
    }

    pub fn open_with_apps_for_entry_id(&mut self, id: &EntryId) {
        let Some(entry) = self
            .state
            .browse
            .entries()
            .iter()
            .find(|entry| &entry.id == id)
            .cloned()
        else {
            return;
        };
        let selection = self.state.browse.selection();
        if selection.len() != 1 || !selection.contains(id) {
            return;
        }
        if self.state.browse.location().local_path().is_none() || entry.kind != EntryKind::File {
            return;
        }
        if !self.entry_still_matches(&entry) {
            self.report_stale_target();
            return;
        }
        self.open_with_apps_for(&entry);
    }

    fn open_with_apps_for(&mut self, entry: &Entry) {
        let name = entry.name.clone();
        let path = entry.path.clone();
        let (content_type, _) = gtk4::gio::content_type_guess(Some(&name), None);
        let apps = gtk4::gio::AppInfo::all_for_type(&content_type);
        if apps.is_empty() {
            self.set_message(
                "没有可用的打开方式",
                "此文件类型没有已安装的桌面应用",
                MessageSeverity::Warning,
            );
            return;
        }
        self.state.open_with_apps = apps;
        self.state.prompt = Some(PromptState::OpenWith { path });
    }

    pub fn launch_open_with_app(&mut self, index: usize) {
        let Some(PromptState::OpenWith { path }) = self.state.prompt.clone() else {
            return;
        };
        let Some(app_info) = self.state.open_with_apps.get(index).cloned() else {
            return;
        };
        let file = gtk4::gio::File::for_path(&path);
        if let Err(error) = app_info.launch(&[file], None::<&gtk4::gio::AppLaunchContext>) {
            self.set_message(
                "无法打开",
                format!("启动应用失败：{error}"),
                MessageSeverity::Error,
            );
        }
        self.state.prompt = None;
    }

    pub fn selected_entries(&self) -> Vec<&Entry> {
        let selection = self.state.browse.selection();
        self.state
            .browse
            .entries()
            .iter()
            .filter(|entry| selection.contains(&entry.id))
            .collect()
    }

    pub fn selected_single_entry(&self) -> Option<&Entry> {
        let selected = self.selected_entries();
        if selected.len() == 1 {
            selected.first().copied()
        } else {
            None
        }
    }

    fn action_request_for(
        &self,
        entries: &[Entry],
        paste_target: Option<PathBuf>,
        terminal_dir: Option<PathBuf>,
    ) -> ActionRequest {
        let location = self.current_location();
        let local = matches!(location, Location::Local(_));
        let local_dir = location.local_path().map(|path| path.to_path_buf());
        let current_volume = local_dir
            .as_ref()
            .and_then(|path| self.state.volume_provider.volume_instance(path))
            .or_else(|| self.state.volume.clone());
        let (trash_available, trash_reason) = match current_volume {
            Some(volume) => match self.state.trash.is_available_for(&volume) {
                Ok(_) => (true, None),
                Err(error) => (false, Some(error.reason())),
            },
            None => (false, Some("当前不是本地位置".to_string())),
        };
        let traversal_dir = terminal_dir.clone().or_else(|| local_dir.clone());
        let has_traversal = match &location {
            Location::Local(_) => traversal_dir
                .as_ref()
                .is_some_and(|path| LocalFs::has_traversal(path)),
            Location::Network(_) => self.state.browse.is_available(),
            Location::DocumentGrant(_) => false,
        };
        let (can_open_terminal, terminal_reason) = match &location {
            Location::Local(_) => match traversal_dir.as_ref() {
                Some(path) if !LocalFs::is_directory(path) => {
                    (false, Some("目录已失效".to_string()))
                }
                Some(path) if !LocalFs::has_traversal(path) => {
                    (false, Some("权限不足".to_string()))
                }
                Some(_) => (true, None),
                None => (false, Some("目录已失效".to_string())),
            },
            Location::Network(_) => (false, Some("位置类型不支持".to_string())),
            Location::DocumentGrant(_) => (false, Some("位置类型不支持".to_string())),
        };
        ActionRequest {
            local,
            sources: entries.iter().map(|entry| entry.path.clone()).collect(),
            target_dir: paste_target.or_else(|| local_dir.clone()),
            clipboard_has_items: self.state.clipboard.is_some(),
            trash_available,
            trash_unavailable_reason: trash_reason,
            has_traversal,
            can_open_terminal,
            terminal_unavailable_reason: terminal_reason,
        }
    }

    fn menu_context_for(
        &self,
        entries: &[Entry],
        paste_target: Option<PathBuf>,
        terminal_dir: Option<PathBuf>,
    ) -> MenuContext {
        let request = self.action_request_for(entries, paste_target, terminal_dir);
        let fs = RealActionFs;
        MenuContext {
            actions: ActionPermissions {
                copy: evaluate(FileAction::Copy, &request, &fs),
                cut: evaluate(FileAction::Cut, &request, &fs),
                rename: evaluate(FileAction::Rename, &request, &fs),
                move_to_trash: evaluate(FileAction::MoveToTrash, &request, &fs),
                paste: evaluate(FileAction::Paste, &request, &fs),
                new_folder: evaluate(FileAction::NewFolder, &request, &fs),
                open_terminal: evaluate(FileAction::OpenTerminal, &request, &fs),
                pin_bookmark: evaluate(FileAction::PinBookmark, &request, &fs),
            },
            trash_has_selection: !self.state.trash_selected.is_empty(),
        }
    }

    pub fn context_for(&self) -> MenuContext {
        let entries: Vec<Entry> = self.selected_entries().into_iter().cloned().collect();
        let local_dir = self.current_local_dir();
        self.menu_context_for(&entries, local_dir.clone(), local_dir)
    }

    fn entry_still_matches(&self, entry: &Entry) -> bool {
        match &entry.id {
            EntryId::Local { device, inode } => LocalFs::symlink_identity(&entry.path)
                .map(|identity| identity.device == *device && identity.inode == *inode)
                .unwrap_or(false),
            EntryId::Network { uri } => entry.path.to_string_lossy() == uri.as_str(),
            EntryId::Synthetic(_) => true,
        }
    }

    pub fn open_item_menu(&mut self, id: EntryId, on_selected: bool) {
        let Some(entry) = self
            .state
            .browse
            .entries()
            .iter()
            .find(|entry| entry.id == id)
            .cloned()
        else {
            return;
        };
        let trigger_focus =
            crate::ui::collection::item_widget_name(self.state.browse.view(), &entry.id);
        let network_location = matches!(self.state.browse.location(), Location::Network(_));
        let use_selection = on_selected && self.state.browse.selection().contains(&id);
        let entries: Vec<Entry> = if use_selection {
            self.selected_entries().into_iter().cloned().collect()
        } else {
            self.select_single(entry.id.clone());
            vec![entry.clone()]
        };
        let primary = entries.first().cloned().unwrap_or_else(|| entry.clone());
        let trigger = if network_location {
            MenuTrigger::NetworkLocation {
                label: primary.name.clone(),
            }
        } else if entries.len() > 1 {
            MenuTrigger::MultiSelection {
                count: entries.len(),
            }
        } else if primary.is_directory() {
            MenuTrigger::SingleDirectory {
                name: primary.name.clone(),
            }
        } else {
            MenuTrigger::SingleFile {
                name: primary.name.clone(),
            }
        };
        let paste_into = if !network_location && entries.len() == 1 && primary.is_directory() {
            Some(primary.clone())
        } else {
            None
        };
        let paste_target = paste_into.as_ref().map(|entry| entry.path.clone());
        let terminal_dir = paste_into.as_ref().map(|entry| entry.path.clone());
        let context = self.menu_context_for(&entries, paste_target, terminal_dir);
        let model = menu_for(&trigger, &context);
        self.state.context_menu = Some(ContextMenuState {
            trigger,
            model,
            target: MenuTarget::Entries {
                entries,
                paste_into,
            },
            trigger_focus: Some(trigger_focus),
        });
        self.focus_after_render = Some("menu-first".to_string());
    }

    pub fn open_blank_menu(&mut self) {
        if self.state.mode == Mode::Trash {
            let selected: Vec<TrashEntry> = self
                .state
                .trash_entries
                .iter()
                .filter(|entry| self.state.trash_selected.contains(&entry.name))
                .cloned()
                .collect();
            let mut context = self.menu_context_for(&[], None, None);
            context.trash_has_selection = !selected.is_empty();
            let model = menu_for(&MenuTrigger::Trash, &context);
            self.state.context_menu = Some(ContextMenuState {
                trigger: MenuTrigger::Trash,
                model,
                target: MenuTarget::Trash { selected },
                trigger_focus: Some("directory-title".to_string()),
            });
            self.focus_after_render = Some("menu-first".to_string());
            return;
        }
        let location = self.state.browse.location().clone();
        let local_dir = location.local_path().map(|path| path.to_path_buf());
        let binding = local_dir
            .as_ref()
            .and_then(|path| capture_path_binding(path, self.state.volume_provider.as_ref()));
        let trigger = match &location {
            Location::Network(network) => MenuTrigger::NetworkLocation {
                label: network.uri.raw.clone(),
            },
            _ => MenuTrigger::BlankDirectory {
                name: location.display_name(Some(&self.state.home)),
            },
        };
        let context = self.menu_context_for(&[], local_dir.clone(), local_dir);
        let model = menu_for(&trigger, &context);
        let target = match &location {
            Location::Network(_) => MenuTarget::NetworkBlank {
                location: location.clone(),
            },
            _ => MenuTarget::BlankDirectory {
                location: location.clone(),
                binding,
            },
        };
        self.state.context_menu = Some(ContextMenuState {
            trigger,
            model,
            target,
            trigger_focus: Some("directory-title".to_string()),
        });
        self.focus_after_render = Some("menu-first".to_string());
    }

    pub fn open_bookmark_menu(&mut self, index: usize) {
        let Some(bookmark) = self.state.bookmarks.bookmarks().get(index).cloned() else {
            return;
        };
        let trigger = MenuTrigger::Bookmark {
            label: bookmark.label.clone(),
        };
        let model = menu_for(&trigger, &self.menu_context_for(&[], None, None));
        self.state.context_menu = Some(ContextMenuState {
            trigger,
            model,
            target: MenuTarget::Bookmark {
                index,
                location: bookmark.location,
            },
            trigger_focus: Some(format!("bookmark-{index}")),
        });
        self.focus_after_render = Some("menu-first".to_string());
    }

    pub fn close_menu(&mut self) {
        let trigger_focus = self
            .state
            .context_menu
            .as_ref()
            .and_then(|menu| menu.trigger_focus.clone());
        let sorting = self.state.sort_popover_open;
        let more_paths = self.state.more_paths_open;
        self.state.context_menu = None;
        self.state.sort_popover_open = false;
        self.state.more_paths_open = false;
        if let Some(focus) = trigger_focus {
            self.focus_after_render = Some(focus);
        } else if sorting {
            self.focus_after_render = Some("focus:action:action.sort".to_string());
        } else if more_paths {
            self.focus_after_render = Some("more-paths".to_string());
        }
    }

    pub fn run_menu_action(&mut self, action: MenuAction) {
        let menu = self.state.context_menu.take();
        let trigger_focus = menu.as_ref().and_then(|menu| menu.trigger_focus.clone());
        if let Some(menu) = &menu {
            if let Some(item) = menu.model.item(action) {
                if !item.enabled {
                    let reason = item
                        .reason
                        .clone()
                        .unwrap_or_else(|| "当前不可用".to_string());
                    self.set_message("无法执行", reason, MessageSeverity::Warning);
                    if let Some(focus) = trigger_focus {
                        self.focus_after_render = Some(focus);
                    }
                    return;
                }
            }
        }
        let target = menu.as_ref().map(|menu| menu.target.clone());
        if let Some(focus) = trigger_focus {
            self.focus_after_render = Some(focus);
        }
        match action {
            MenuAction::Open => {
                if self.state.mode == Mode::Trash {
                    return;
                }
                match &target {
                    Some(MenuTarget::Entries { entries, .. }) if entries.len() == 1 => {
                        let entry = entries[0].clone();
                        if self.entry_still_matches(&entry) {
                            self.open_entry(entry);
                        } else {
                            self.report_stale_target();
                        }
                    }
                    Some(MenuTarget::Bookmark { index, location }) => {
                        let current = self
                            .state
                            .bookmarks
                            .bookmarks()
                            .get(*index)
                            .map(|bookmark| bookmark.location.clone());
                        if current.as_ref() == Some(location) {
                            self.open_bookmark(*index);
                        } else {
                            self.set_message("书签已变化", "未打开位置", MessageSeverity::Error);
                        }
                    }
                    Some(MenuTarget::NetworkBlank {
                        location: Location::Network(network),
                    }) => {
                        if let Err(error) = self.open_network_location(network.uri.clone()) {
                            self.set_message("无法打开网络目录", error, MessageSeverity::Error);
                        }
                    }
                    None => {
                        if let Some(entry) = self.selected_single_entry().cloned() {
                            if self.entry_still_matches(&entry) {
                                self.open_entry(entry);
                            } else {
                                self.report_stale_target();
                            }
                        } else if let Some(entry) = self.focused_entry() {
                            if self.entry_still_matches(&entry) {
                                self.open_entry(entry);
                            } else {
                                self.report_stale_target();
                            }
                        }
                    }
                    _ => {}
                }
            }
            MenuAction::OpenWith => {
                if let Some(entry) = target_entries(&target)
                    .into_iter()
                    .next()
                    .or_else(|| self.selected_single_entry().cloned())
                {
                    if self.entry_still_matches(&entry) {
                        self.open_with_apps_for(&entry);
                    } else {
                        self.report_stale_target();
                    }
                }
            }
            MenuAction::Paste => match &target {
                Some(MenuTarget::Entries {
                    paste_into: Some(entry),
                    ..
                }) => {
                    if self.entry_still_matches(entry) {
                        self.paste_clipboard_to(entry.path.clone());
                    } else {
                        self.report_stale_target();
                    }
                }
                Some(MenuTarget::BlankDirectory {
                    binding: Some(binding),
                    ..
                }) => {
                    if verify_path_binding(binding, self.state.volume_provider.as_ref()) {
                        self.paste_clipboard_to(binding.path.clone());
                    } else {
                        self.set_message(
                            "无法粘贴",
                            "目标目录已变化，未提交作业",
                            MessageSeverity::Error,
                        );
                    }
                }
                Some(MenuTarget::BlankDirectory { binding: None, .. }) => {
                    self.set_message("无法粘贴", "目标目录已失效", MessageSeverity::Error);
                }
                None => {
                    if let Some(dir) = self.current_local_dir() {
                        self.paste_clipboard_to(dir);
                    }
                }
                _ => {}
            },
            MenuAction::PinBookmark => match &target {
                Some(target) => self.pin_menu_target(target),
                None => self.pin_current_location(),
            },
            MenuAction::OpenTerminal => match &target {
                Some(MenuTarget::Entries { entries, .. })
                    if entries.len() == 1 && entries[0].is_directory() =>
                {
                    if self.entry_still_matches(&entries[0]) {
                        self.request_open_terminal_in_dir(entries[0].path.clone());
                    } else {
                        self.report_stale_target();
                    }
                }
                Some(MenuTarget::BlankDirectory {
                    binding: Some(binding),
                    ..
                }) => {
                    if verify_path_binding(binding, self.state.volume_provider.as_ref()) {
                        self.request_open_terminal_in_dir(binding.path.clone());
                    } else {
                        self.set_message("无法在此会话打开", "目录已变", MessageSeverity::Error);
                    }
                }
                Some(MenuTarget::BlankDirectory { binding: None, .. }) => {
                    self.set_message("无法在此会话打开", "当前目录已失效", MessageSeverity::Error);
                }
                Some(MenuTarget::NetworkBlank { .. }) => {
                    self.set_message("无法在此会话打开", "位置类型不支持", MessageSeverity::Error);
                }
                None => self.request_open_terminal_for_target(),
                _ => {}
            },
            MenuAction::Cut | MenuAction::Copy => {
                let entries = if target.is_some() {
                    target_entries(&target)
                } else {
                    self.selected_entries().into_iter().cloned().collect()
                };
                if entries.is_empty() {
                    return;
                }
                if !entries.iter().all(|entry| self.entry_still_matches(entry)) {
                    self.report_stale_target();
                    return;
                }
                self.set_clipboard_for(&entries, action == MenuAction::Cut);
            }
            MenuAction::Rename => {
                let entry = target_entries(&target)
                    .into_iter()
                    .next()
                    .or_else(|| self.selected_single_entry().cloned());
                if let Some(entry) = entry {
                    if !self.entry_still_matches(&entry) {
                        self.report_stale_target();
                        return;
                    }
                    let name = entry.name.clone();
                    let path = entry.path.clone();
                    let identity = LocalFs::symlink_identity(&entry.path).ok();
                    self.state.prompt = Some(PromptState::Rename {
                        path,
                        identity,
                        name,
                        error: None,
                    });
                    self.focus_after_render = Some("dialog-entry".to_string());
                }
            }
            MenuAction::MoveToTrash => {
                let entries = if target.is_some() {
                    target_entries(&target)
                } else {
                    self.selected_entries().into_iter().cloned().collect()
                };
                if entries.is_empty() {
                    return;
                }
                if !entries.iter().all(|entry| self.entry_still_matches(entry)) {
                    self.report_stale_target();
                    return;
                }
                self.move_entries_to_trash(entries);
            }
            MenuAction::Properties => match &target {
                Some(MenuTarget::Trash { selected }) => {
                    if let Some(entry) = selected.first() {
                        self.open_properties_for_trash(entry);
                    }
                }
                Some(MenuTarget::Entries { entries, .. }) if entries.len() == 1 => {
                    let entry = entries[0].clone();
                    if self.entry_still_matches(&entry) {
                        self.open_properties_for(&entry);
                    } else {
                        self.report_stale_target();
                    }
                }
                _ => self.open_properties(),
            },
            MenuAction::NewFolder => {
                let target_dir = match &target {
                    Some(MenuTarget::BlankDirectory {
                        binding: Some(binding),
                        ..
                    }) => {
                        if verify_path_binding(binding, self.state.volume_provider.as_ref()) {
                            Some(binding.path.clone())
                        } else {
                            self.set_message(
                                "无法新建文件夹",
                                "目录已变化，未提交",
                                MessageSeverity::Error,
                            );
                            None
                        }
                    }
                    Some(MenuTarget::BlankDirectory { binding: None, .. }) => None,
                    None => self.current_local_dir(),
                    _ => None,
                };
                if let Some(target_dir) = target_dir {
                    self.request_new_folder_in(target_dir);
                }
            }
            MenuAction::Sort => {
                self.state.sort_popover_open = true;
                self.focus_after_render = Some(format!(
                    "focus:option:{}",
                    crate::ui::render::sort_key(self.state.browse.sort())
                ));
            }
            MenuAction::ToggleHidden => {
                let next = !self.state.browse.show_hidden();
                self.set_hidden(next);
            }
            MenuAction::RemoveBookmark => {
                if let Some(MenuTarget::Bookmark { index, .. }) = &target {
                    self.remove_bookmark(*index);
                }
            }
            MenuAction::RestoreSelected => {
                if let Some(MenuTarget::Trash { selected }) = &target {
                    self.restore_trash_entries(selected);
                } else {
                    self.restore_selected_trash();
                }
            }
            MenuAction::EmptyTrash => {
                if let Some(scope) = self.state.trash_scope.clone() {
                    if !self.state.trash_entries.is_empty() {
                        self.state.prompt = Some(PromptState::EmptyTrash {
                            scope_dir: scope.trash_dir,
                            entries: self.state.trash_entries.clone(),
                        });
                        self.focus_after_render = Some("dialog-cancel".to_string());
                    }
                }
            }
        }
    }

    fn report_stale_target(&mut self) {
        self.set_message(
            "对象已变化",
            "未对同名替代对象执行操作",
            MessageSeverity::Error,
        );
        self.refresh();
    }

    pub fn focused_entry(&self) -> Option<Entry> {
        let focus = self.state.browse.selection().focus()?;
        self.state
            .browse
            .entries()
            .iter()
            .find(|entry| &entry.id == focus)
            .cloned()
    }

    fn set_clipboard_for(&mut self, entries: &[Entry], cut: bool) {
        let sources: Vec<PathBuf> = entries.iter().map(|entry| entry.path.clone()).collect();
        if sources.is_empty() {
            return;
        }
        self.state.clipboard = Some(ClipboardState { sources, cut });
    }

    fn paste_clipboard_to(&mut self, target_dir: PathBuf) {
        let Some(clipboard) = self.state.clipboard.clone() else {
            self.set_message("无法粘贴", "剪贴板为空", MessageSeverity::Warning);
            return;
        };
        if !LocalFs::is_directory(&target_dir) {
            self.set_message("无法粘贴", "目标目录已失效", MessageSeverity::Error);
            return;
        }
        if !LocalFs::can_write_dir(&target_dir) {
            self.set_message("无法粘贴", "目标目录不可写", MessageSeverity::Error);
            return;
        }
        let kind = if clipboard.cut {
            JobKind::Move
        } else {
            JobKind::Copy
        };
        self.submit_job(kind, clipboard.sources, target_dir);
    }

    pub fn pin_current_location(&mut self) {
        let current = self.current_location();
        let (location, label, has_traversal) = match &current {
            Location::Local(_) => {
                if let Some(entry) = self
                    .selected_single_entry()
                    .filter(|entry| entry.is_directory())
                {
                    (
                        Location::Local(LocalLocation::new(entry.path.clone())),
                        entry.name.clone(),
                        LocalFs::has_traversal(&entry.path),
                    )
                } else {
                    let label = current.display_name(Some(&self.state.home));
                    let has_traversal = current.local_path().is_some_and(LocalFs::has_traversal);
                    (current.clone(), label, has_traversal)
                }
            }
            Location::Network(_) => {
                let selected = self
                    .selected_single_entry()
                    .filter(|entry| entry.is_directory())
                    .and_then(|entry| match &entry.id {
                        EntryId::Network { uri } => {
                            location::parse_network_address(uri).ok().map(|uri| {
                                (
                                    Location::Network(NetworkLocation { uri }),
                                    entry.name.clone(),
                                )
                            })
                        }
                        _ => None,
                    });
                match selected {
                    Some((location, label)) => (location, label, true),
                    None => (
                        current.clone(),
                        current.display_name(Some(&self.state.home)),
                        self.state.browse.is_available(),
                    ),
                }
            }
            Location::DocumentGrant(_) => (
                current.clone(),
                current.display_name(Some(&self.state.home)),
                false,
            ),
        };
        self.pin_location(location, label, has_traversal);
    }

    fn pin_location(&mut self, location: Location, label: String, has_traversal: bool) {
        match self.state.bookmarks.pin(location, label, has_traversal) {
            Ok(()) => {
                if let Some(error) = self.state.bookmarks.last_error() {
                    self.set_message("书签保存失败", error.to_string(), MessageSeverity::Error);
                }
            }
            Err(error) => {
                self.set_message("无法固定到书签", error.reason(), MessageSeverity::Error)
            }
        }
    }

    fn pin_menu_target(&mut self, target: &MenuTarget) {
        match target {
            MenuTarget::Entries { entries, .. } if entries.len() == 1 => {
                let entry = &entries[0];
                if entry.is_directory() {
                    if !self.entry_still_matches(entry) {
                        self.report_stale_target();
                        return;
                    }
                    let location = match self.state.browse.location() {
                        Location::Network(_) => match &entry.id {
                            EntryId::Network { uri } => location::parse_network_address(uri)
                                .ok()
                                .map(|uri| Location::Network(NetworkLocation { uri })),
                            _ => None,
                        },
                        _ => Some(Location::Local(LocalLocation::new(entry.path.clone()))),
                    };
                    if let Some(location) = location {
                        let has_traversal = match &location {
                            Location::Local(local) => LocalFs::has_traversal(&local.path),
                            Location::Network(_) => self.state.browse.is_available(),
                            Location::DocumentGrant(_) => false,
                        };
                        self.pin_location(location, entry.name.clone(), has_traversal);
                    }
                } else {
                    self.pin_current_location();
                }
            }
            MenuTarget::BlankDirectory { location, binding } => {
                if let Some(binding) = binding {
                    if !verify_path_binding(binding, self.state.volume_provider.as_ref()) {
                        self.set_message("对象已变化", "未固定到书签", MessageSeverity::Error);
                        return;
                    }
                }
                let label = location.display_name(Some(&self.state.home));
                let has_traversal = location.local_path().is_some_and(LocalFs::has_traversal);
                self.pin_location(location.clone(), label, has_traversal);
            }
            MenuTarget::NetworkBlank { location } => {
                let label = location.display_name(Some(&self.state.home));
                let has_traversal = self.state.browse.is_available();
                self.pin_location(location.clone(), label, has_traversal);
            }
            _ => {}
        }
    }

    pub fn open_bookmark(&mut self, index: usize) {
        let Some(bookmark) = self.state.bookmarks.bookmarks().get(index).cloned() else {
            return;
        };
        match &bookmark.location {
            Location::Local(local) => {
                if !LocalFs::is_directory(&local.path) {
                    self.set_message(
                        "无法打开书签",
                        format!("{} 已失效或不存在", local.path.display()),
                        MessageSeverity::Error,
                    );
                    return;
                }
                if !LocalFs::can_read_dir(&local.path) {
                    self.set_message(
                        "无法打开书签",
                        "当前用户没有该目录的访问权限",
                        MessageSeverity::Error,
                    );
                    return;
                }
                self.navigate(bookmark.location.clone(), true);
            }
            Location::Network(network) => {
                if let Err(error) = self.open_network_location(network.uri.clone()) {
                    self.set_message("无法打开书签", error, MessageSeverity::Error);
                }
            }
            Location::DocumentGrant(_) => {
                self.set_message(
                    "无法打开书签",
                    "位置类型不支持书签导航",
                    MessageSeverity::Error,
                );
            }
        }
    }

    pub fn remove_bookmark(&mut self, index: usize) {
        if let Err(error) = self.state.bookmarks.remove(index) {
            self.set_message("书签保存失败", error.reason(), MessageSeverity::Error);
        } else if let Some(error) = self.state.bookmarks.last_error() {
            self.set_message("书签保存失败", error.to_string(), MessageSeverity::Error);
        }
    }

    pub fn start_edit_address(&mut self) {
        if self.state.mode == Mode::Trash || self.state.network_panel.is_some() {
            return;
        }
        let text = self
            .state
            .browse
            .location()
            .display_path(Some(&self.state.home));
        self.state.editing_address = Some(AddressEdit { text, error: None });
        self.focus_after_render = Some("address-entry".to_string());
    }

    pub fn cancel_edit_address(&mut self) {
        self.state.editing_address = None;
        self.focus_after_render = Some("edit-address".to_string());
    }

    pub fn submit_address(&mut self, text: String) {
        match location::parse_address(&text) {
            Ok(location::AddressTarget::Local(path)) => {
                if !path.exists() {
                    self.set_address_error("目录不存在或所在卷已卸载");
                    return;
                }
                if !LocalFs::is_directory(&path) {
                    self.set_address_error("该地址不是目录");
                    return;
                }
                if !LocalFs::can_read_dir(&path) {
                    self.set_address_error("权限不足，无法访问该目录");
                    return;
                }
                self.state.editing_address = None;
                self.navigate(Location::Local(LocalLocation::new(path)), true);
            }
            Ok(location::AddressTarget::Network(uri)) => match self.open_network_location(uri) {
                Ok(()) => {
                    self.state.editing_address = None;
                }
                Err(error) => self.set_address_error(&error),
            },
            Err(error) => self.set_address_error(&error.reason()),
        }
    }

    fn set_address_error(&mut self, reason: &str) {
        if let Some(edit) = &mut self.state.editing_address {
            edit.error = Some(reason.to_string());
        }
        self.focus_after_render = Some("address-entry".to_string());
    }

    pub fn move_selection_to_trash(&mut self) {
        let entries: Vec<Entry> = self.selected_entries().into_iter().cloned().collect();
        self.move_entries_to_trash(entries);
    }

    fn move_entries_to_trash(&mut self, entries: Vec<Entry>) {
        if entries.is_empty() {
            return;
        }
        let Some(volume) = self.current_volume() else {
            self.set_message(
                "无法移入回收站",
                "当前不是可识别的本地卷",
                MessageSeverity::Error,
            );
            return;
        };
        let mut moved = 0usize;
        let mut failures = Vec::new();
        for entry in entries {
            if !self.entry_still_matches(&entry) {
                failures.push(format!("{}：对象已变化，未移入回收站", entry.name));
                continue;
            }
            match self.state.trash.move_to_trash(&entry.path, &volume) {
                Ok(_) => moved += 1,
                Err(error) => failures.push(format!("{}：{}", entry.name, error.reason())),
            }
        }
        if failures.is_empty() {
            self.set_message(
                "已移入回收站",
                format!("{moved} 项已移入回收站"),
                MessageSeverity::Success,
            );
        } else {
            self.set_message(
                "部分项目移入回收站失败",
                format!("已移入 {moved} 项；{}", failures.join("；")),
                MessageSeverity::Error,
            );
        }
        self.refresh();
    }

    pub fn restore_selected_trash(&mut self) {
        let selected: Vec<TrashEntry> = self
            .state
            .trash_entries
            .iter()
            .filter(|entry| self.state.trash_selected.contains(&entry.name))
            .cloned()
            .collect();
        self.restore_trash_entries(&selected);
    }

    fn restore_trash_entries(&mut self, selected: &[TrashEntry]) {
        if selected.is_empty() {
            self.set_message(
                "恢复选中项",
                "请先选择要恢复的回收站项目",
                MessageSeverity::Warning,
            );
            return;
        }
        let mut restored = 0usize;
        let mut failures = Vec::new();
        for entry in selected {
            match self.state.trash.restore(entry) {
                Ok(TrashItemResult::Restored { .. }) => restored += 1,
                Ok(TrashItemResult::Removed { name }) => {
                    failures.push(format!("{name}：对象已移除，未恢复"))
                }
                Ok(TrashItemResult::Failed { name, reason }) => {
                    failures.push(format!("{name}：{reason}"))
                }
                Err(error) => failures.push(format!("{}：{}", entry.name, error.reason())),
            }
        }
        if failures.is_empty() {
            self.set_message(
                "已恢复",
                format!("已恢复 {restored} 项"),
                MessageSeverity::Success,
            );
        } else {
            self.set_message(
                "部分项目恢复失败",
                format!("已恢复 {restored} 项；{}", failures.join("；")),
                MessageSeverity::Error,
            );
        }
        self.reload_trash();
    }

    pub fn confirm_empty_trash(&mut self) {
        let (scope_dir, entries) = match self.state.prompt.clone() {
            Some(PromptState::EmptyTrash { scope_dir, entries }) => (scope_dir, entries),
            _ => {
                let Some(scope) = self.state.trash_scope.clone() else {
                    self.state.prompt = None;
                    self.set_message(
                        "回收站不可用",
                        "当前没有可操作的回收站范围",
                        MessageSeverity::Error,
                    );
                    return;
                };
                (scope.trash_dir, self.state.trash_entries.clone())
            }
        };
        if scope_dir.as_os_str().is_empty() {
            self.state.prompt = None;
            self.set_message(
                "回收站不可用",
                "当前没有可操作的回收站范围",
                MessageSeverity::Error,
            );
            return;
        }
        let results = self.state.trash.empty_in_scope(&entries, &scope_dir);
        let failures: Vec<String> = results
            .into_iter()
            .filter_map(|result| match result {
                TrashItemResult::Failed { name, reason } => Some(format!("{name}：{reason}")),
                _ => None,
            })
            .collect();
        self.state.prompt = None;
        if failures.is_empty() {
            self.set_message(
                "回收站已清空",
                "当前回收站项目已移除",
                MessageSeverity::Success,
            );
        } else {
            self.set_message(
                "清空回收站部分失败",
                failures.join("；"),
                MessageSeverity::Error,
            );
        }
        self.reload_trash();
    }

    fn request_new_folder_in(&mut self, target_dir: PathBuf) {
        self.state.prompt = Some(PromptState::NewFolder {
            target_dir,
            name: String::new(),
            error: None,
        });
        self.focus_after_render = Some("dialog-entry".to_string());
    }

    pub fn confirm_new_folder(&mut self, name: String) {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.contains('/') {
            if let Some(PromptState::NewFolder { error, .. }) = &mut self.state.prompt {
                *error = Some("请输入有效的文件夹名称".to_string());
            }
            self.focus_after_render = Some("dialog-entry".to_string());
            return;
        }
        let Some(PromptState::NewFolder { target_dir, .. }) = self.state.prompt.clone() else {
            self.focus_after_render = Some("dialog-entry".to_string());
            return;
        };
        if !LocalFs::is_directory(&target_dir) || !LocalFs::can_write_dir(&target_dir) {
            if let Some(PromptState::NewFolder { error, .. }) = &mut self.state.prompt {
                *error = Some("目标目录已失效或不可写".to_string());
            }
            self.focus_after_render = Some("dialog-entry".to_string());
            return;
        }
        let target = target_dir.join(trimmed);
        if target.exists() {
            if let Some(PromptState::NewFolder { error, .. }) = &mut self.state.prompt {
                *error = Some("同名项已存在，未覆盖".to_string());
            }
            self.focus_after_render = Some("dialog-entry".to_string());
            return;
        }
        match std::fs::create_dir(&target) {
            Ok(()) => {
                self.state.prompt = None;
                self.refresh();
                self.set_message(
                    "已新建文件夹",
                    trimmed.to_string(),
                    MessageSeverity::Success,
                );
            }
            Err(error) => {
                if let Some(PromptState::NewFolder { error: slot, .. }) = &mut self.state.prompt {
                    *slot = Some(format!("无法新建文件夹：{error}"));
                }
                self.focus_after_render = Some("dialog-entry".to_string());
            }
        }
    }

    pub fn confirm_rename(&mut self, name: String) {
        let trimmed = name.trim();
        let Some(PromptState::Rename { path, identity, .. }) = self.state.prompt.clone() else {
            return;
        };
        if trimmed.is_empty() || trimmed.contains('/') {
            if let Some(PromptState::Rename { error, .. }) = &mut self.state.prompt {
                *error = Some("请输入有效的名称".to_string());
            }
            self.focus_after_render = Some("dialog-entry".to_string());
            return;
        }
        let Some(parent) = path.parent() else {
            self.focus_after_render = Some("dialog-entry".to_string());
            return;
        };
        if let Some(expected) = identity {
            let current = LocalFs::symlink_identity(&path).ok();
            if current != Some(expected) {
                if let Some(PromptState::Rename { error, .. }) = &mut self.state.prompt {
                    *error = Some("对象已变化，未重命名".to_string());
                }
                self.focus_after_render = Some("dialog-entry".to_string());
                return;
            }
        }
        if !LocalFs::can_remove_entry(&path) || !LocalFs::can_write_dir(parent) {
            if let Some(PromptState::Rename { error, .. }) = &mut self.state.prompt {
                *error = Some("没有修改所在目录的权限".to_string());
            }
            self.focus_after_render = Some("dialog-entry".to_string());
            return;
        }
        let target = parent.join(trimmed);
        if target == path {
            self.state.prompt = None;
            return;
        }
        if target.exists() {
            if let Some(PromptState::Rename { error, .. }) = &mut self.state.prompt {
                *error = Some("同名项已存在，未覆盖".to_string());
            }
            self.focus_after_render = Some("dialog-entry".to_string());
            return;
        }
        match std::fs::rename(&path, &target) {
            Ok(()) => {
                self.state.prompt = None;
                self.refresh();
                self.set_message("已重命名", trimmed.to_string(), MessageSeverity::Success);
            }
            Err(error) => {
                if let Some(PromptState::Rename { error: slot, .. }) = &mut self.state.prompt {
                    *slot = Some(format!("无法重命名：{error}"));
                }
                self.focus_after_render = Some("dialog-entry".to_string());
            }
        }
    }

    pub fn open_properties(&mut self) {
        if self.state.mode == Mode::Trash {
            let Some(entry) = self
                .state
                .trash_entries
                .iter()
                .find(|entry| self.state.trash_selected.contains(&entry.name))
                .cloned()
            else {
                return;
            };
            self.open_properties_for_trash(&entry);
            return;
        }
        let Some(entry) = self.selected_single_entry().cloned() else {
            self.set_message("属性", "请选择一个项目以查看属性", MessageSeverity::Warning);
            return;
        };
        if !self.entry_still_matches(&entry) {
            self.report_stale_target();
            return;
        }
        self.open_properties_for(&entry);
    }

    fn open_properties_for_trash(&mut self, entry: &TrashEntry) {
        let rows = vec![
            PropertyRow {
                label: "名称",
                value: FieldValue::Available(entry.name.clone()),
            },
            PropertyRow {
                label: "所在位置",
                value: FieldValue::Available("回收站".to_string()),
            },
            PropertyRow {
                label: "类型",
                value: FieldValue::Available("回收站项目".to_string()),
            },
            PropertyRow {
                label: "原位置",
                value: FieldValue::Available(entry.original_path.display().to_string()),
            },
            PropertyRow {
                label: "删除时间",
                value: FieldValue::Available(entry.deletion_date.clone()),
            },
        ];
        self.state.properties = Some(Ok(PropertySnapshot { rows }));
        self.state.property_target = Some(entry.trash_path.clone());
        self.state.show_properties = true;
        if self.state.narrow {
            self.state.show_sidebar = false;
        }
    }

    fn open_properties_for(&mut self, entry: &Entry) {
        let location_display = match self.current_location() {
            Location::Network(network) => network.uri.raw.clone(),
            _ => self.current_location().display_path(Some(&self.state.home)),
        };
        let snapshot = if matches!(self.current_location(), Location::Network(_))
            || entry.path.starts_with("smb://")
            || entry.path.starts_with("sftp://")
        {
            Ok(PropertySnapshot {
                rows: vec![
                    PropertyRow {
                        label: "名称",
                        value: FieldValue::Available(entry.name.clone()),
                    },
                    PropertyRow {
                        label: "所在位置",
                        value: FieldValue::Available(location_display.clone()),
                    },
                    PropertyRow {
                        label: "类型",
                        value: FieldValue::Available(entry.type_label()),
                    },
                    PropertyRow {
                        label: "修改时间",
                        value: FieldValue::Unavailable("网络位置未提供".to_string()),
                    },
                    PropertyRow {
                        label: "大小",
                        value: match entry.size {
                            Some(size) => FieldValue::Available(format_size_optional(Some(size))),
                            None => FieldValue::Unavailable("大小不可读取".to_string()),
                        },
                    },
                ],
            })
        } else {
            read_properties(&entry.path, &location_display, &RealMetadataSource)
                .map_err(|error| error.reason())
        };
        self.state.properties = Some(snapshot);
        self.state.property_target = Some(entry.path.clone());
        self.state.show_properties = true;
        if self.state.narrow {
            self.state.show_sidebar = false;
        }
        self.refresh_properties_if_open();
    }

    fn refresh_properties_if_open(&mut self) {
        let Some(target) = self.state.property_target.clone() else {
            return;
        };
        if self.state.mode == Mode::Trash || self.state.properties.is_none() {
            return;
        }
        if self.current_local_dir().is_none() || !target.is_absolute() {
            return;
        }
        let location_display = self.current_location().display_path(Some(&self.state.home));
        let snapshot = read_properties(&target, &location_display, &RealMetadataSource)
            .map_err(|error| error.reason());
        self.state.properties = Some(snapshot);
    }

    pub fn close_properties(&mut self) {
        self.state.properties = None;
        self.state.property_target = None;
        self.state.show_properties = false;
    }

    pub fn request_open_terminal_for_target(&mut self) {
        let target = if let Some(entry) = self.selected_single_entry() {
            if entry.is_directory() {
                Some(entry.path.clone())
            } else {
                self.current_local_dir()
            }
        } else {
            self.current_local_dir()
        };
        let Some(dir) = target else {
            self.set_message(
                "无法在此会话打开",
                "当前没有可核实的本地目录",
                MessageSeverity::Error,
            );
            return;
        };
        self.request_open_terminal_in_dir(dir);
    }

    fn request_open_terminal_in_dir(&mut self, dir: PathBuf) {
        let location = Location::Local(LocalLocation::new(dir));
        self.request_open_terminal(&location);
    }

    pub fn request_open_terminal(&mut self, location: &Location) {
        let Some(context) = self.state.handoff_context.clone() else {
            self.set_message(
                "无法在此会话打开",
                "未核实当前登录与窗口，未打开终端",
                MessageSeverity::Error,
            );
            return;
        };
        let request_id = RequestId(format!("req-{}", self.state.request_counter + 1));
        let display = Some(location.display_name(Some(&self.state.home)));
        match build_handoff_request(&context, request_id, location, display, &RealHandoffFs) {
            Ok(request) => {
                if self.state.handoff.active_matches(&request) {
                    self.state
                        .handoff
                        .refresh(self.state.handoff_session.as_ref());
                    self.state.handoff_visible = true;
                    return;
                }
                self.state.request_counter += 1;
                let stage = self
                    .state
                    .handoff
                    .begin(request, self.state.handoff_session.as_ref());
                self.state.handoff_visible = true;
                if let HandoffStage::Failed(reason) = stage {
                    self.set_message(
                        reason.label(),
                        "未打开终端，也不会改用主目录",
                        MessageSeverity::Error,
                    );
                }
            }
            Err(rejection) => {
                self.set_message(
                    rejection.label(),
                    "未打开终端，也不会改用主目录",
                    MessageSeverity::Error,
                );
            }
        }
    }

    pub fn handoff_cancel(&mut self) {
        self.state
            .handoff
            .cancel(self.state.handoff_session.as_ref());
    }

    pub fn handoff_refresh(&mut self) {
        self.state
            .handoff
            .refresh(self.state.handoff_session.as_ref());
    }

    pub fn handoff_refresh_list(&mut self) {
        self.refresh();
    }

    pub fn handoff_dismiss(&mut self) {
        self.state.handoff.dismiss_feedback();
        self.state.handoff_visible = false;
    }

    pub fn submit_job(&mut self, kind: JobKind, sources: Vec<PathBuf>, target_dir: PathBuf) {
        let id = self.state.next_job_id;
        self.state.next_job_id += 1;
        let job = preflight(
            id,
            JobRequest {
                kind,
                sources,
                target_dir,
            },
            &RealJobFs,
        );
        let index = self.state.jobs.len();
        self.state.jobs.push(job.clone());
        match job.phase {
            JobPhase::Rejected => {
                self.set_message(
                    "作业未开始",
                    job.error.unwrap_or_else(|| "目标无效".to_string()),
                    MessageSeverity::Error,
                );
            }
            JobPhase::AwaitingConflict => {
                self.state.prompt = Some(PromptState::Conflict { job_index: index });
            }
            JobPhase::Running => {
                self.start_job(index);
            }
            JobPhase::Finished => {
                if job.failed_count() > 0 {
                    self.set_message("作业未执行", job.summary(), MessageSeverity::Error);
                }
            }
            JobPhase::Cancelled => {}
        }
    }

    fn start_job(&mut self, index: usize) {
        if self.state.active_jobs.contains_job(index) {
            return;
        }
        let Some(job) = self.state.jobs.get(index).cloned() else {
            return;
        };
        let cancel = CancelToken::new();
        let cancel_thread = cancel.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut current = job;
            run_job(&mut current, &RealJobFs, &cancel_thread, &mut |snapshot| {
                let _ = sender.send(snapshot.clone());
            });
            let _ = sender.send(current);
        });
        self.state.active_jobs.push(ActiveJobRun {
            job_index: index,
            cancel,
            receiver,
        });
        self.state.show_jobs = true;
    }

    pub fn resolve_conflict(&mut self, choice: ConflictChoice) {
        let Some(PromptState::Conflict { job_index }) = self.state.prompt.clone() else {
            return;
        };
        let Some(job) = self.state.jobs.get_mut(job_index) else {
            self.state.prompt = None;
            return;
        };
        if let Err(error) = resolve_all(job, choice, &RealJobFs) {
            self.set_message("冲突处理失败", error, MessageSeverity::Error);
            self.state.prompt = None;
            return;
        }
        self.state.prompt = None;
        if choice == ConflictChoice::Cancel {
            self.set_message("已取消", "未改动任何文件", MessageSeverity::Info);
        } else {
            self.start_job(job_index);
        }
    }

    pub fn cancel_job(&mut self, index: usize) {
        self.state.active_jobs.cancel_job(index);
    }

    pub fn begin_window_close(&mut self) -> bool {
        if self.state.active_jobs.is_empty() {
            return true;
        }
        self.state.active_jobs.cancel_all();
        self.state.closing = true;
        false
    }

    pub fn undo_job(&mut self, index: usize) {
        let Some(job) = self.state.jobs.get(index) else {
            return;
        };
        let results = undo_job(job, &RealJobFs);
        let undone = results
            .iter()
            .filter(|result| matches!(result, UndoResult::Undone { .. }))
            .count();
        let refusals: Vec<String> = results
            .iter()
            .filter_map(|result| match result {
                UndoResult::Refused { reason, .. } => Some(reason.clone()),
                _ => None,
            })
            .collect();
        if refusals.is_empty() {
            self.set_message(
                "已撤销",
                format!("已撤销 {undone} 项"),
                MessageSeverity::Success,
            );
        } else {
            self.set_message(
                "部分撤销未执行",
                format!("已撤销 {undone} 项；{}", refusals.join("；")),
                MessageSeverity::Warning,
            );
        }
        self.refresh();
    }

    pub fn poll_active_jobs(&mut self) -> bool {
        let result = self.state.active_jobs.poll(&mut self.state.jobs);
        let mut changed = result.changed;
        for index in result.finished_indices {
            if let Some(job) = self.state.jobs.get(index).cloned() {
                let summary = job.summary();
                if job.phase == JobPhase::Cancelled {
                    self.set_message("作业已取消", summary, MessageSeverity::Warning);
                } else if job.is_partial() || job.failed_count() > 0 {
                    self.set_message("作业部分完成", summary, MessageSeverity::Warning);
                } else {
                    self.set_message(
                        &format!("{}完成", job.kind.label()),
                        summary,
                        MessageSeverity::Success,
                    );
                }
            }
            if self
                .state
                .jobs
                .get(index)
                .is_some_and(|job| job.kind == JobKind::Move)
                && self.state.clipboard.as_ref().is_some_and(|clip| clip.cut)
            {
                self.state.clipboard = None;
            }
            self.refresh();
            changed = true;
        }
        changed
    }

    pub fn begin_drop(&mut self, sources: Vec<PathBuf>, target_dir: PathBuf) {
        let target_display = location::display_path(&target_dir, Some(&self.state.home));
        match evaluate_drop(&sources, &target_dir, &target_display, &DisplayDropFs) {
            Ok(model) => {
                let source_bindings: Option<Vec<PathBinding>> = sources
                    .iter()
                    .map(|path| capture_path_binding(path, self.state.volume_provider.as_ref()))
                    .collect();
                let target_binding =
                    capture_path_binding(&target_dir, self.state.volume_provider.as_ref());
                match (source_bindings, target_binding) {
                    (Some(source_bindings), Some(target_binding)) => {
                        self.state.drop_menu = Some(DropMenuState {
                            sources,
                            target_dir,
                            model,
                            source_bindings,
                            target_binding,
                        });
                    }
                    _ => {
                        self.set_message(
                            "无法拖放到此处",
                            "无法核实源或目标对象身份",
                            MessageSeverity::Error,
                        );
                    }
                }
            }
            Err(rejection) => {
                self.set_message("无法拖放到此处", rejection.reason(), MessageSeverity::Error);
            }
        }
    }

    pub fn choose_drop_option(&mut self, option: DropOption) {
        let Some(drop) = self.state.drop_menu.clone() else {
            return;
        };
        self.state.drop_menu = None;
        if option == DropOption::Cancel {
            return;
        }
        if let Err(reason) = verify_drop_binding(&drop, option, self.state.volume_provider.as_ref())
        {
            self.set_message("拖放已失效", reason, MessageSeverity::Error);
            return;
        }
        match option {
            DropOption::CopyHere => self.submit_job(JobKind::Copy, drop.sources, drop.target_dir),
            DropOption::MoveHere => self.submit_job(JobKind::Move, drop.sources, drop.target_dir),
            DropOption::Cancel => {}
        }
    }

    pub fn dismiss_message(&mut self) {
        self.state.message = None;
    }

    pub fn toggle_sidebar(&mut self) {
        self.state.show_sidebar = !self.state.show_sidebar;
        if self.state.narrow && self.state.show_sidebar {
            self.state.show_properties = false;
        }
    }

    pub fn toggle_properties(&mut self) {
        self.state.show_properties = !self.state.show_properties;
        if self.state.narrow && self.state.show_properties {
            self.state.show_sidebar = false;
        }
    }

    pub fn toggle_jobs(&mut self) {
        self.state.show_jobs = !self.state.show_jobs;
    }

    pub fn cancel_prompt_or_drop(&mut self) -> bool {
        if let Some(PromptState::Conflict { .. }) = self.state.prompt {
            self.resolve_conflict(ConflictChoice::Cancel);
            return true;
        }
        if self.state.prompt.take().is_some() {
            self.focus_after_render = Some("directory-title".to_string());
            return true;
        }
        if self.state.drop_menu.take().is_some() {
            self.focus_after_render = Some("directory-title".to_string());
            return true;
        }
        false
    }
}

fn map_network_error(error: NetworkError) -> UnavailableReason {
    let title = error.title();
    match error {
        NetworkError::InvalidAddress(detail) => UnavailableReason::InvalidAddress(detail),
        NetworkError::NotADirectory(detail) => UnavailableReason::NotADirectory(detail),
        NetworkError::NoProvider(detail)
        | NetworkError::AccessDenied(detail)
        | NetworkError::Disconnected(detail) => {
            UnavailableReason::NetworkUnavailable(format!("{title}：{detail}"))
        }
    }
}

fn network_entry_fingerprint(entries: &[Entry]) -> Vec<(String, EntryKind, Option<u64>, bool)> {
    entries
        .iter()
        .map(|entry| (entry.name.clone(), entry.kind, entry.size, entry.symlink))
        .collect()
}

fn target_entries(target: &Option<MenuTarget>) -> Vec<Entry> {
    match target {
        Some(MenuTarget::Entries { entries, .. }) => entries.clone(),
        _ => Vec::new(),
    }
}

fn capture_path_binding(path: &Path, provider: &dyn VolumeProvider) -> Option<PathBinding> {
    let identity = LocalFs::symlink_identity(path).ok()?;
    let volume = provider.volume_instance(path)?;
    Some(PathBinding {
        path: path.to_path_buf(),
        identity,
        volume,
    })
}

fn verify_path_binding(binding: &PathBinding, provider: &dyn VolumeProvider) -> bool {
    let identity = LocalFs::symlink_identity(&binding.path).ok();
    let volume = provider.volume_instance(&binding.path);
    identity == Some(binding.identity) && volume == Some(binding.volume.clone())
}

fn verify_drop_binding(
    drop: &DropMenuState,
    option: DropOption,
    provider: &dyn VolumeProvider,
) -> Result<(), String> {
    if let Some(state) = drop
        .model
        .options
        .iter()
        .find(|state| state.option == option)
    {
        if !state.enabled {
            return Err(state
                .reason
                .clone()
                .unwrap_or_else(|| "该动作不可用".to_string()));
        }
    }
    if !LocalFs::is_directory(&drop.target_dir)
        || !verify_path_binding(&drop.target_binding, provider)
    {
        return Err("目标目录已变化，未提交作业".to_string());
    }
    if !LocalFs::can_write_dir(&drop.target_dir) {
        return Err("目标目录不可写".to_string());
    }
    for source in &drop.source_bindings {
        if !verify_path_binding(source, provider) {
            return Err(format!(
                "源对象 {} 已变化，未提交作业",
                source.path.display()
            ));
        }
        let readable = if LocalFs::is_directory(&source.path) {
            LocalFs::can_read_dir(&source.path)
        } else {
            LocalFs::can_read_file(&source.path)
        };
        if !readable {
            return Err(format!("源对象 {} 不可读", source.path.display()));
        }
        if option == DropOption::MoveHere && !LocalFs::can_remove_entry(&source.path) {
            return Err(format!("不能移除源对象 {}", source.path.display()));
        }
    }
    Ok(())
}

pub fn view_action(view: ViewMode) -> &'static str {
    match view {
        ViewMode::List => "list",
        ViewMode::Grid => "grid",
    }
}

pub fn entry_from_trash(entry: &TrashEntry) -> Entry {
    Entry {
        id: EntryId::Synthetic(format!("trash:{}", entry.name)),
        name: entry.name.clone(),
        path: entry.trash_path.clone(),
        kind: EntryKind::File,
        size: None,
        modified: None,
        hidden: false,
        symlink: false,
    }
}

pub fn build_app(options: &UiOptions, application: Option<&Application>) -> SharedApp {
    theme::install_css();
    let state = AppState::new(options);
    let window = ApplicationWindow::builder()
        .title("文件")
        .default_width(options.width)
        .default_height(options.height)
        .build();
    if let Some(application) = application {
        window.set_application(Some(application));
    }
    window.add_css_class("files-window");

    let titlebar = HeaderBar::new();
    titlebar.add_css_class("files-titlebar");
    titlebar.set_show_title_buttons(true);
    titlebar.set_decoration_layout(Some(":minimize,maximize,close"));
    let titlebar_heading = GtkBox::new(Orientation::Horizontal, 0);
    titlebar_heading.set_focusable(true);
    titlebar_heading.set_widget_name("titlebar-title");
    titlebar_heading.add_css_class("files-titlebar-heading");
    titlebar_heading.set_accessible_role(gtk4::AccessibleRole::Heading);
    let titlebar_start = GtkBox::new(Orientation::Horizontal, 8);
    let titlebar_icon = Image::from_icon_name("folder-symbolic");
    titlebar_icon.set_pixel_size(18);
    titlebar_icon.add_css_class("files-titlebar-icon");
    titlebar_start.append(&titlebar_icon);
    let titlebar_title = Label::new(Some("文件"));
    titlebar_title.add_css_class("files-titlebar-title");
    titlebar_title.set_xalign(0.0);
    titlebar_heading.append(&titlebar_title);
    titlebar_start.append(&titlebar_heading);
    titlebar.pack_start(&titlebar_start);
    titlebar.set_title_widget(Some(&GtkBox::new(Orientation::Horizontal, 0)));
    window.set_titlebar(Some(&titlebar));

    let root = GtkBox::new(Orientation::Vertical, 0);
    root.add_css_class("files-content");
    if state.narrow {
        root.add_css_class("files-narrow");
    }
    let title = GtkBox::new(Orientation::Vertical, 2);
    title.add_css_class("files-header");
    title.set_visible(false);
    let nav_row = GtkBox::new(Orientation::Horizontal, 8);
    nav_row.add_css_class("files-navrow");
    let path_bar = GtkBox::new(Orientation::Horizontal, 4);
    path_bar.add_css_class("files-pathbar");
    let search_bar = GtkBox::new(Orientation::Horizontal, 8);
    search_bar.add_css_class("files-searchbar");
    nav_row.append(&path_bar);
    nav_row.append(&search_bar);
    let command_bar = GtkBox::new(Orientation::Horizontal, 6);
    command_bar.add_css_class("files-commandbar");
    let body = GtkBox::new(Orientation::Horizontal, 0);
    body.set_vexpand(true);
    let sidebar = GtkBox::new(Orientation::Vertical, 4);
    sidebar.add_css_class("files-sidebar");
    let center = GtkBox::new(Orientation::Vertical, 4);
    center.add_css_class("files-center");
    center.set_hexpand(true);
    center.set_vexpand(true);
    let properties = GtkBox::new(Orientation::Vertical, 6);
    properties.add_css_class("files-properties");
    let feedback = GtkBox::new(Orientation::Horizontal, 6);
    let handoff_bar = GtkBox::new(Orientation::Horizontal, 6);
    output_status_padding(&handoff_bar);
    let status_bar = GtkBox::new(Orientation::Horizontal, 12);
    status_bar.add_css_class("files-statusbar");

    root.append(&title);
    root.append(&nav_row);
    root.append(&command_bar);
    root.append(&body);
    root.append(&feedback);
    root.append(&handoff_bar);
    root.append(&status_bar);
    window.set_child(Some(&root));

    let ui = WindowUi {
        root,
        titlebar_heading,
        titlebar_title,
        title,
        nav_row,
        path_bar,
        search_bar,
        command_bar,
        body,
        sidebar,
        center,
        properties,
        feedback,
        handoff_bar,
        status_bar,
    };
    let app = Rc::new(RefCell::new(App {
        state,
        window: window.clone(),
        ui,
        bindings: HashMap::new(),
        bar_views: Vec::new(),
        body_views: Vec::new(),
        dialog_views: Vec::new(),
        dialog_window: None,
        dialog_kind: None,
        fixture_window: None,
        jobs_window: None,
        context_popover: None,
        auxiliary_popover: None,
        menu_generation: 0,
        focus_after_render: None,
        exit_after_ms: options.exit_after_ms,
        desktop_observer: None,
        presentation_revision: 0,
    }));

    install_timers(&app);
    install_key_controller(&app);
    install_window_handlers(&app);
    if options.observe_desktop {
        install_desktop_observer(&app);
    }

    {
        let initial = options
            .initial_path
            .clone()
            .unwrap_or_else(|| app.borrow().state.home.clone());
        let mut guard = app.borrow_mut();
        guard.navigate(Location::Local(LocalLocation::new(initial)), true);
        if let Some(demo) = &options.demo {
            render::apply_demo(&mut guard, demo);
        }
        guard.apply_presentation_classes();
    }
    if let Some(window) = app.borrow().fixture_window.clone() {
        if let Some(application) = application {
            window.set_application(Some(application));
        }
    }
    render::render_all(&app);
    app
}

fn output_status_padding(bar: &GtkBox) {
    bar.set_margin_start(12);
    bar.set_margin_end(12);
    bar.set_margin_top(4);
    bar.set_margin_bottom(4);
}

fn install_window_handlers(shared: &SharedApp) {
    let weak = Rc::downgrade(shared);
    shared.borrow().window.connect_close_request(move |_| {
        let Some(shared) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        let proceed = shared.borrow_mut().begin_window_close();
        if proceed {
            glib::Propagation::Proceed
        } else {
            glib::Propagation::Stop
        }
    });
    if let Some(ms) = shared.borrow().exit_after_ms {
        let weak = Rc::downgrade(shared);
        glib::timeout_add_local_once(Duration::from_millis(ms), move || {
            if let Some(shared) = weak.upgrade() {
                let window = shared.borrow().window.clone();
                window.close();
            }
        });
    }
}

fn install_timers(shared: &SharedApp) {
    // SDK control event pump: SDK views stay alive in bar/body/dialog vectors.
    {
        let weak = Rc::downgrade(shared);
        glib::timeout_add_local(Duration::from_millis(30), move || {
            let Some(shared) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let events: Vec<(String, UserEventKind)> = {
                let app = shared.borrow();
                let mut events = Vec::new();
                for view in app
                    .bar_views
                    .iter()
                    .chain(app.body_views.iter())
                    .chain(app.dialog_views.iter())
                {
                    while let Ok(event) = view.user_events().try_recv() {
                        events.push((event.action_id.as_str().to_string(), event.kind));
                    }
                }
                events
            };
            if events.is_empty() {
                return glib::ControlFlow::Continue;
            }
            let mut search_only = true;
            for (action_id, kind) in events {
                let binding = {
                    let app = shared.borrow();
                    app.bindings.get(&action_id).cloned()
                };
                if action_id != "search.submit" {
                    search_only = false;
                }
                if let Some(binding) = binding {
                    let mut app = shared.borrow_mut();
                    match (binding, kind) {
                        (ViewBinding::Activated(f), UserEventKind::Activated) => f(&mut app),
                        (ViewBinding::Switch(f), UserEventKind::SwitchRequested { desired }) => {
                            f(&mut app, desired)
                        }
                        (ViewBinding::Field(f), UserEventKind::FieldEditRequested { value }) => {
                            f(&mut app, value)
                        }
                        (
                            ViewBinding::Selection(f),
                            UserEventKind::SelectionRequested { value },
                        ) => f(&mut app, value),
                        _ => {}
                    }
                }
            }
            if search_only {
                render::render_dynamic(&shared);
            } else {
                render::render_all(&shared);
            }
            glib::ControlFlow::Continue
        });
    }
    // Job progress pump.
    {
        let weak = Rc::downgrade(shared);
        glib::timeout_add_local(Duration::from_millis(40), move || {
            let Some(shared) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let (changed, should_close) = {
                let mut app = shared.borrow_mut();
                let changed = app.poll_active_jobs();
                let should_close = app.state.closing && app.state.active_jobs.is_empty();
                (changed, should_close)
            };
            if changed {
                render::render_dynamic(&shared);
            }
            if should_close {
                let window = shared.borrow().window.clone();
                window.close();
            }
            glib::ControlFlow::Continue
        });
    }
    // Directory watcher: re-read after change or continuity gap.
    {
        let weak = Rc::downgrade(shared);
        glib::timeout_add_local(Duration::from_millis(1500), move || {
            let Some(shared) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let changed = {
                let mut app = shared.borrow_mut();
                let jobs_active = !app.state.active_jobs.is_empty();
                app.tick_watch(jobs_active)
            };
            if changed {
                render::render_all(&shared);
            }
            glib::ControlFlow::Continue
        });
    }
}

fn install_key_controller(shared: &SharedApp) {
    let weak = Rc::downgrade(shared);
    let controller = gtk4::EventControllerKey::new();
    controller.set_propagation_phase(gtk4::PropagationPhase::Capture);
    controller.connect_key_pressed(move |_, key, _, modifiers| {
        let Some(shared) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        handle_key_pressed(&shared, key, modifiers)
    });
    shared.borrow().window.add_controller(controller);
}

fn handle_key_pressed(
    shared: &SharedApp,
    key: gtk4::gdk::Key,
    modifiers: gtk4::gdk::ModifierType,
) -> glib::Propagation {
    let ctrl = modifiers.contains(gtk4::gdk::ModifierType::CONTROL_MASK);
    if ctrl && key == gtk4::gdk::Key::l {
        let mut app = shared.borrow_mut();
        app.start_edit_address();
        drop(app);
        render::render_all(shared);
        return glib::Propagation::Stop;
    }
    if ctrl && key == gtk4::gdk::Key::f {
        let mut app = shared.borrow_mut();
        app.focus_after_render = Some("search-entry".to_string());
        drop(app);
        render::render_dynamic(shared);
        return glib::Propagation::Stop;
    }
    if key == gtk4::gdk::Key::Escape {
        let mut changed = false;
        {
            let mut app = shared.borrow_mut();
            if app.cancel_prompt_or_drop() {
                changed = true;
            } else if app.state.context_menu.is_some()
                || app.state.sort_popover_open
                || app.state.more_paths_open
            {
                app.close_menu();
                changed = true;
            } else if app.state.editing_address.is_some() {
                app.cancel_edit_address();
                changed = true;
            }
        }
        if changed {
            render::render_all(shared);
            return glib::Propagation::Stop;
        }
    }
    glib::Propagation::Proceed
}

pub fn print_presentation() -> Result<(), String> {
    gtk4::init().map_err(|error| error.to_string())?;
    let observer = DesktopObserver::new().ok_or("no desktop observer")?;
    let inputs = observer.inputs();
    let preferences = observed_preferences(&inputs);
    let resolved = preferences.resolve();
    println!(
        "source=desktop injected=false titlebar.blur={:?} popup.blur={:?} shadow={:?} \
         outer_rounding={:?} titlebar.material_contrast={:?} popup.material_contrast={:?} \
         composited={:?} theme={:?} reduced_transparency={:?} \
         titlebar_opaque={} popup_opaque={} no_shadow={}",
        preferences.titlebar.blur,
        preferences.popup.blur,
        preferences.shadow,
        preferences.outer_rounding,
        preferences.titlebar.material_contrast,
        preferences.popup.material_contrast,
        inputs.composited,
        resolved.theme,
        inputs.gsettings_reduced_transparency,
        resolved.titlebar_opaque,
        resolved.popup_opaque,
        resolved.no_shadow,
    );
    Ok(())
}

pub fn run(options: UiOptions) {
    let builder = Application::builder().application_id("org.luwe.Files");
    let application = if options.self_check {
        builder.flags(gio::ApplicationFlags::NON_UNIQUE).build()
    } else {
        builder.build()
    };
    let options_for_activate = options.clone();
    let keepalive: Rc<RefCell<Option<SharedApp>>> = Rc::new(RefCell::new(None));
    let keepalive_for_activate = Rc::clone(&keepalive);
    application.connect_activate(move |application| {
        let options = options_for_activate.clone();
        let app = build_app(&options, Some(application));
        *keepalive_for_activate.borrow_mut() = Some(Rc::clone(&app));
        let fixture = app.borrow().fixture_window.clone();
        if let Some(window) = fixture {
            window.present();
            if let Some(ms) = options.exit_after_ms {
                let window = window.clone();
                let application = application.clone();
                glib::timeout_add_local_once(Duration::from_millis(ms), move || {
                    window.close();
                    application.quit();
                });
            }
        } else {
            app.borrow().window.present();
        }
        let weak = Rc::downgrade(&app);
        if options.self_check {
            run_self_check(&weak);
        }
    });
    let code = application.run_with_args(&["luwe-files"]);
    drop(keepalive);
    if options.self_check {
        eprintln!("self-check failed: application exited before checks completed");
        std::process::exit(1);
    }
    std::process::exit(code.into());
}

fn run_self_check(weak: &Weak<RefCell<App>>) {
    let weak = weak.clone();
    glib::timeout_add_local_once(Duration::from_millis(250), move || {
        if let Some(shared) = weak.upgrade() {
            let mut app = shared.borrow_mut();
            let checks = render::self_check(&mut app);
            drop(app);
            let interactive_errors = render::interactive_self_check(&shared);
            let key_errors = key_self_check(&shared);
            let window = shared.borrow().window.clone();
            window.close();
            let mut errors = match checks {
                Ok(()) => Vec::new(),
                Err(errors) => errors,
            };
            errors.extend(interactive_errors);
            errors.extend(key_errors);
            if !errors.is_empty() {
                eprintln!("self-check failed: {}", errors.join("; "));
                std::process::exit(1);
            }
            println!("luwe-files self-check ok");
            std::process::exit(0);
        }
    });
}

fn key_self_check(shared: &SharedApp) -> Vec<String> {
    let mut errors = Vec::new();
    let (before_location, before_index, before_len) = {
        let app = shared.borrow();
        (
            app.state.browse.location().clone(),
            app.state.browse.history_index(),
            app.state.browse.history().len(),
        )
    };
    let _ = handle_key_pressed(
        shared,
        gtk4::gdk::Key::l,
        gtk4::gdk::ModifierType::CONTROL_MASK,
    );
    if shared.borrow().state.editing_address.is_none() {
        errors.push("Ctrl+L should start editing the address without panicking".to_string());
    }
    if render::find_widget_by_name(&shared.borrow().window, "address-entry").is_none() {
        errors.push("Ctrl+L should render an address entry".to_string());
    }
    let _ = handle_key_pressed(
        shared,
        gtk4::gdk::Key::Escape,
        gtk4::gdk::ModifierType::empty(),
    );
    let app = shared.borrow();
    if app.state.editing_address.is_some() {
        errors.push("Esc should close address editing".to_string());
    }
    if render::find_widget_by_name(&app.window, "address-entry").is_some() {
        errors.push("Esc should remove the address entry".to_string());
    }
    if app.state.browse.location() != &before_location
        || app.state.browse.history_index() != before_index
        || app.state.browse.history().len() != before_len
    {
        errors.push("cancelling address editing must not change navigation".to_string());
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(id: u64) -> Job {
        Job {
            id,
            kind: JobKind::Copy,
            target_dir: PathBuf::from("/tmp"),
            items: Vec::new(),
            phase: JobPhase::Running,
            error: None,
        }
    }

    #[test]
    fn active_jobs_poll_each_job_and_cancel_only_the_selected_job() {
        let mut jobs = vec![job(1), job(2)];
        let (first_sender, first_receiver) = std::sync::mpsc::channel();
        let (second_sender, second_receiver) = std::sync::mpsc::channel();
        let first_cancel = CancelToken::new();
        let second_cancel = CancelToken::new();
        let mut active = ActiveJobs::default();
        active.push(ActiveJobRun {
            job_index: 0,
            cancel: first_cancel.clone(),
            receiver: first_receiver,
        });
        active.push(ActiveJobRun {
            job_index: 1,
            cancel: second_cancel.clone(),
            receiver: second_receiver,
        });

        active.cancel_job(0);
        assert!(first_cancel.is_cancelled());
        assert!(!second_cancel.is_cancelled());
        assert!(active.contains_job(0) && active.contains_job(1));

        let mut finished_first = job(1);
        finished_first.phase = JobPhase::Finished;
        finished_first.error = Some("first finished".into());
        first_sender.send(finished_first).unwrap();
        drop(first_sender);
        let result = active.poll(&mut jobs);
        assert_eq!(result.finished_indices, vec![0]);
        assert_eq!(jobs[0].error.as_deref(), Some("first finished"));
        assert_eq!(jobs[1].phase, JobPhase::Running);
        assert!(!active.contains_job(0));
        assert!(active.contains_job(1));

        let mut finished_second = job(2);
        finished_second.phase = JobPhase::Finished;
        second_sender.send(finished_second).unwrap();
        drop(second_sender);
        let result = active.poll(&mut jobs);
        assert_eq!(result.finished_indices, vec![1]);
        assert!(active.is_empty());
    }

    #[test]
    fn active_jobs_ignores_duplicate_index_registration() {
        let (first_sender, first_receiver) = std::sync::mpsc::channel();
        let (second_sender, second_receiver) = std::sync::mpsc::channel();
        let mut active = ActiveJobs::default();
        active.push(ActiveJobRun {
            job_index: 0,
            cancel: CancelToken::new(),
            receiver: first_receiver,
        });
        active.push(ActiveJobRun {
            job_index: 0,
            cancel: CancelToken::new(),
            receiver: second_receiver,
        });
        let mut jobs = vec![job(1)];
        let mut snapshot = job(1);
        snapshot.error = Some("original receiver".into());
        first_sender.send(snapshot).unwrap();
        let mut duplicate = job(1);
        duplicate.error = Some("duplicate receiver".into());
        assert!(second_sender.send(duplicate).is_err());
        drop(first_sender);
        drop(second_sender);
        active.poll(&mut jobs);
        assert_eq!(jobs[0].error.as_deref(), Some("original receiver"));
    }

    fn all_available() -> PresentationPreferences {
        PresentationPreferences {
            titlebar: SurfaceCapabilities::available(),
            popup: SurfaceCapabilities::available(),
            shadow: Capability::Available,
            outer_rounding: Capability::Available,
            ..PresentationPreferences::default()
        }
    }

    #[test]
    fn presentation_preferences_resolve_material_and_frame_fallbacks() {
        let unknown = PresentationPreferences::default().resolve();
        assert_eq!(
            unknown,
            Presentation {
                theme: Theme::Light,
                high_contrast: false,
                titlebar_opaque: false,
                popup_opaque: false,
                no_shadow: false,
                outer_square: false,
                titlebar_material: false,
                popup_material: false,
            },
            "unknown capabilities must not force fallbacks or enable material"
        );

        let available = all_available().resolve();
        assert!(!available.titlebar_opaque && !available.popup_opaque);
        assert!(!available.no_shadow && !available.outer_square);
        assert!(available.titlebar_material && available.popup_material);

        let dark = PresentationPreferences {
            theme: ThemePreference::Dark,
            ..all_available()
        }
        .resolve();
        assert_eq!(dark.theme, Theme::Dark);
        assert!(!dark.titlebar_opaque && !dark.popup_opaque);
        assert!(dark.titlebar_material && dark.popup_material);

        let high_contrast = PresentationPreferences {
            theme: ThemePreference::Dark,
            high_contrast: true,
            ..all_available()
        }
        .resolve();
        assert_eq!(high_contrast.theme, Theme::HighContrast);
        assert!(high_contrast.high_contrast);
        assert!(high_contrast.titlebar_opaque && high_contrast.popup_opaque);
        assert!(high_contrast.no_shadow);
        assert!(!high_contrast.titlebar_material && !high_contrast.popup_material);

        for flag in ["reduced_transparency", "no_compositing"] {
            let mut preferences = all_available();
            match flag {
                "reduced_transparency" => preferences.reduced_transparency = true,
                _ => preferences.no_compositing = true,
            }
            let resolved = preferences.resolve();
            assert!(
                resolved.titlebar_opaque && resolved.popup_opaque && resolved.no_shadow,
                "{flag} must require opaque surfaces without shadows"
            );
            assert!(!resolved.titlebar_material && !resolved.popup_material);
        }

        let mut no_blur = all_available();
        no_blur.titlebar.blur = Capability::Unavailable;
        no_blur.popup.blur = Capability::Unavailable;
        let no_blur = no_blur.resolve();
        assert!(no_blur.titlebar_opaque && no_blur.popup_opaque);
        assert!(
            !no_blur.no_shadow,
            "missing blur alone must not disable an available shadow"
        );
        assert!(!no_blur.titlebar_material && !no_blur.popup_material);

        let no_shadow = PresentationPreferences {
            shadow: Capability::Unavailable,
            ..all_available()
        }
        .resolve();
        assert!(no_shadow.no_shadow);
        assert!(!no_shadow.titlebar_opaque && !no_shadow.popup_opaque);
        assert!(
            no_shadow.titlebar_material && no_shadow.popup_material,
            "missing shadow alone must keep available material"
        );

        let low_contrast_material = PresentationPreferences {
            titlebar: SurfaceCapabilities {
                material_contrast: Capability::Unavailable,
                ..SurfaceCapabilities::available()
            },
            popup: SurfaceCapabilities {
                material_contrast: Capability::Unavailable,
                ..SurfaceCapabilities::available()
            },
            ..all_available()
        }
        .resolve();
        assert!(low_contrast_material.titlebar_opaque && low_contrast_material.popup_opaque);
        assert!(
            !low_contrast_material.no_shadow,
            "low-contrast material falls back to solids without forcing shadow removal"
        );

        let square_frame = PresentationPreferences {
            outer_rounding: Capability::Unavailable,
            ..all_available()
        }
        .resolve();
        assert!(square_frame.outer_square);
        assert!(!square_frame.titlebar_opaque && !square_frame.popup_opaque);
        assert!(!square_frame.no_shadow);
        assert!(
            square_frame.titlebar_material && square_frame.popup_material,
            "missing outer rounding alone must keep available material"
        );

        let titlebar_blur_off = PresentationPreferences {
            titlebar: SurfaceCapabilities {
                blur: Capability::Unavailable,
                ..SurfaceCapabilities::available()
            },
            ..all_available()
        }
        .resolve();
        assert!(titlebar_blur_off.titlebar_opaque && !titlebar_blur_off.titlebar_material);
        assert!(!titlebar_blur_off.popup_opaque && titlebar_blur_off.popup_material);

        let popup_blur_off = PresentationPreferences {
            popup: SurfaceCapabilities {
                blur: Capability::Unavailable,
                ..SurfaceCapabilities::available()
            },
            ..all_available()
        }
        .resolve();
        assert!(!popup_blur_off.titlebar_opaque && popup_blur_off.titlebar_material);
        assert!(popup_blur_off.popup_opaque && !popup_blur_off.popup_material);

        let titlebar_contrast_off = PresentationPreferences {
            titlebar: SurfaceCapabilities {
                material_contrast: Capability::Unavailable,
                ..SurfaceCapabilities::available()
            },
            ..all_available()
        }
        .resolve();
        assert!(titlebar_contrast_off.titlebar_opaque);
        assert!(!titlebar_contrast_off.popup_opaque && titlebar_contrast_off.popup_material);

        let popup_contrast_off = PresentationPreferences {
            popup: SurfaceCapabilities {
                material_contrast: Capability::Unavailable,
                ..SurfaceCapabilities::available()
            },
            ..all_available()
        }
        .resolve();
        assert!(!popup_contrast_off.titlebar_opaque && popup_contrast_off.titlebar_material);
        assert!(popup_contrast_off.popup_opaque);

        let mut limited = all_available();
        limited.theme = ThemePreference::Dark;
        limited.high_contrast = true;
        limited.reduced_transparency = true;
        limited.no_compositing = true;
        limited.titlebar.blur = Capability::Unavailable;
        limited.popup.blur = Capability::Unavailable;
        limited.shadow = Capability::Unavailable;
        limited.outer_rounding = Capability::Unavailable;
        let limited = limited.resolve();
        assert!(limited.titlebar_opaque && limited.popup_opaque);
        assert!(limited.no_shadow && limited.outer_square);
        assert!(!limited.titlebar_material && !limited.popup_material);

        let restored = all_available().resolve();
        assert_eq!(
            restored, available,
            "withdrawing presentation limits must restore the original token values"
        );
    }

    #[test]
    fn material_acquisition_follows_the_presented_surface() {
        let available = all_available();
        let unknown = PresentationPreferences::default();

        assert!(
            !available.resolve_material(MaterialSurface::Titlebar, MaterialState::default()),
            "an unselected solid surface must not start material"
        );
        assert!(
            available.resolve_material(
                MaterialSurface::Titlebar,
                MaterialState {
                    selected: true,
                    present: false,
                    contrast_verified: true,
                }
            ),
            "selected material must restore when blur and contrast are both readable and true"
        );
        assert!(
            unknown.resolve_material(
                MaterialSurface::Titlebar,
                MaterialState {
                    selected: true,
                    present: true,
                    contrast_verified: true,
                }
            ),
            "already-present material must survive all-true to all-unknown while contrast still applies"
        );
        assert!(
            !unknown.resolve_material(
                MaterialSurface::Popup,
                MaterialState {
                    selected: true,
                    present: true,
                    contrast_verified: false,
                }
            ),
            "unconfirmed contrast must fall back to a solid surface"
        );
        assert!(
            !unknown.resolve_material(
                MaterialSurface::Popup,
                MaterialState {
                    selected: false,
                    present: false,
                    contrast_verified: true,
                }
            ),
            "a solid surface must stay solid through true to unknown"
        );

        for surface in [MaterialSurface::Titlebar, MaterialSurface::Popup] {
            let mut state = MaterialState {
                selected: true,
                present: true,
                contrast_verified: true,
            };
            assert!(available.resolve_material(surface, state));
            let mut blur_false = available;
            match surface {
                MaterialSurface::Titlebar => blur_false.titlebar.blur = Capability::Unavailable,
                MaterialSurface::Popup => blur_false.popup.blur = Capability::Unavailable,
            }
            assert!(!blur_false.resolve_material(surface, state));
            state.present = false;
            let mut blur_unknown = available;
            match surface {
                MaterialSurface::Titlebar => blur_unknown.titlebar.blur = Capability::Unknown,
                MaterialSurface::Popup => blur_unknown.popup.blur = Capability::Unknown,
            }
            assert!(
                !blur_unknown.resolve_material(surface, state),
                "false to unknown must stay solid"
            );
            assert!(
                available.resolve_material(surface, state),
                "true after unknown must restore the selected material"
            );
        }

        let present = MaterialState {
            selected: true,
            present: true,
            contrast_verified: true,
        };
        let mut titlebar_blur_off = available;
        titlebar_blur_off.titlebar.blur = Capability::Unavailable;
        assert!(
            !titlebar_blur_off.resolve_material(MaterialSurface::Titlebar, present)
                && titlebar_blur_off.resolve_material(MaterialSurface::Popup, present),
            "only the affected titlebar surface must fall back"
        );
        let mut popup_blur_off = available;
        popup_blur_off.popup.blur = Capability::Unavailable;
        assert!(
            popup_blur_off.resolve_material(MaterialSurface::Titlebar, present)
                && !popup_blur_off.resolve_material(MaterialSurface::Popup, present),
            "swapping the affected surface must swap the material fallback"
        );
        let mut titlebar_contrast_off = available;
        titlebar_contrast_off.titlebar.material_contrast = Capability::Unavailable;
        assert!(
            !titlebar_contrast_off.resolve_material(MaterialSurface::Titlebar, present)
                && titlebar_contrast_off.resolve_material(MaterialSurface::Popup, present),
            "titlebar material contrast failure must not clear the popup material"
        );
        let mut popup_contrast_off = available;
        popup_contrast_off.popup.material_contrast = Capability::Unavailable;
        assert!(
            popup_contrast_off.resolve_material(MaterialSurface::Titlebar, present)
                && !popup_contrast_off.resolve_material(MaterialSurface::Popup, present),
            "popup material contrast failure must not clear the titlebar material"
        );

        for forced in [
            PresentationPreferences {
                high_contrast: true,
                ..all_available()
            },
            PresentationPreferences {
                reduced_transparency: true,
                ..all_available()
            },
            PresentationPreferences {
                no_compositing: true,
                ..all_available()
            },
        ] {
            assert!(!forced.resolve_material(
                MaterialSurface::Titlebar,
                MaterialState {
                    selected: true,
                    present: true,
                    contrast_verified: true,
                }
            ));
        }
    }

    #[test]
    fn observed_desktop_signals_map_to_presentation_preferences() {
        let neutral = observed_preferences(&DesktopObservationInputs::default());
        assert_eq!(neutral, PresentationPreferences::default());
        assert_eq!(neutral.theme, ThemePreference::Light);
        let neutral_resolved = neutral.resolve();
        assert!(!neutral_resolved.titlebar_opaque && !neutral_resolved.popup_opaque);
        assert!(!neutral_resolved.no_shadow && !neutral_resolved.outer_square);
        assert!(!neutral_resolved.titlebar_material && !neutral_resolved.popup_material);

        let dark = observed_preferences(&DesktopObservationInputs {
            gsettings_color_scheme: Some("prefer-dark".to_string()),
            ..DesktopObservationInputs::default()
        });
        assert_eq!(dark.theme, ThemePreference::Dark);

        let gtk_dark = observed_preferences(&DesktopObservationInputs {
            gtk_color_scheme: Some(GtkColorScheme::Dark),
            ..DesktopObservationInputs::default()
        });
        assert_eq!(gtk_dark.theme, ThemePreference::Dark);

        let gtk_light = observed_preferences(&DesktopObservationInputs {
            gtk_color_scheme: Some(GtkColorScheme::Light),
            gtk_theme_name: Some("Adwaita-dark".to_string()),
            ..DesktopObservationInputs::default()
        });
        assert_eq!(gtk_light.theme, ThemePreference::Light);

        let gtk_unsupported = observed_preferences(&DesktopObservationInputs {
            gtk_color_scheme: Some(GtkColorScheme::Unsupported),
            prefer_dark_theme: Some(true),
            ..DesktopObservationInputs::default()
        });
        assert_eq!(gtk_unsupported.theme, ThemePreference::Dark);

        let prefer_dark = observed_preferences(&DesktopObservationInputs {
            prefer_dark_theme: Some(true),
            ..DesktopObservationInputs::default()
        });
        assert_eq!(prefer_dark.theme, ThemePreference::Dark);

        let theme_dark = observed_preferences(&DesktopObservationInputs {
            gtk_theme_name: Some("Adwaita-dark".to_string()),
            ..DesktopObservationInputs::default()
        });
        assert_eq!(theme_dark.theme, ThemePreference::Dark);

        let gsettings_light_wins_over_gtk_dark = observed_preferences(&DesktopObservationInputs {
            gsettings_color_scheme: Some("prefer-light".to_string()),
            gtk_color_scheme: Some(GtkColorScheme::Dark),
            ..DesktopObservationInputs::default()
        });
        assert_eq!(
            gsettings_light_wins_over_gtk_dark.theme,
            ThemePreference::Light
        );

        for high_contrast_input in [
            DesktopObservationInputs {
                gsettings_high_contrast: Some(true),
                ..DesktopObservationInputs::default()
            },
            DesktopObservationInputs {
                gtk_contrast: Some(GtkContrast::More),
                ..DesktopObservationInputs::default()
            },
            DesktopObservationInputs {
                gtk_theme_name: Some("HighContrast".to_string()),
                ..DesktopObservationInputs::default()
            },
        ] {
            let preferences = observed_preferences(&high_contrast_input);
            assert!(preferences.high_contrast);
            assert_eq!(preferences.resolve().theme, Theme::HighContrast);
        }

        for no_high_contrast in [
            GtkContrast::Unsupported,
            GtkContrast::NoPreference,
            GtkContrast::Less,
        ] {
            let preferences = observed_preferences(&DesktopObservationInputs {
                gtk_contrast: Some(no_high_contrast),
                ..DesktopObservationInputs::default()
            });
            assert!(!preferences.high_contrast);
        }

        let no_compositor = observed_preferences(&DesktopObservationInputs {
            composited: Some(false),
            ..DesktopObservationInputs::default()
        });
        assert!(no_compositor.no_compositing);
        assert!(no_compositor.resolve().titlebar_opaque);
        assert!(no_compositor.resolve().no_shadow);

        let no_blur = observed_preferences(&DesktopObservationInputs {
            blur_available: Some(false),
            ..DesktopObservationInputs::default()
        });
        assert_eq!(no_blur.titlebar.blur, Capability::Unavailable);
        assert_eq!(no_blur.popup.blur, Capability::Unavailable);
        assert!(no_blur.resolve().titlebar_opaque && no_blur.resolve().popup_opaque);
        assert!(!no_blur.resolve().no_shadow);
        assert!(!no_blur.no_compositing);
        assert!(!no_blur.resolve().titlebar_material);

        let composited_rgba_does_not_disable_blur =
            observed_preferences(&DesktopObservationInputs {
                composited: Some(true),
                ..DesktopObservationInputs::default()
            });
        assert_eq!(
            composited_rgba_does_not_disable_blur.titlebar.blur,
            Capability::Unknown
        );
        assert!(
            !composited_rgba_does_not_disable_blur
                .resolve()
                .titlebar_opaque
        );
        assert!(
            !composited_rgba_does_not_disable_blur
                .resolve()
                .titlebar_material
        );

        let blur_and_contrast_available = observed_preferences(&DesktopObservationInputs {
            blur_available: Some(true),
            material_contrast_sufficient: Some(true),
            shadow_available: Some(true),
            outer_rounding_available: Some(true),
            ..DesktopObservationInputs::default()
        });
        assert_eq!(blur_and_contrast_available, all_available());
        assert!(blur_and_contrast_available.resolve().titlebar_material);
        assert!(blur_and_contrast_available.resolve().popup_material);

        let blur_available_contrast_unknown = observed_preferences(&DesktopObservationInputs {
            blur_available: Some(true),
            ..DesktopObservationInputs::default()
        });
        assert!(
            !blur_available_contrast_unknown.resolve().titlebar_material,
            "unknown material contrast must not enable material"
        );

        let no_shadow = observed_preferences(&DesktopObservationInputs {
            shadow_available: Some(false),
            ..DesktopObservationInputs::default()
        });
        assert_eq!(no_shadow.shadow, Capability::Unavailable);
        assert!(no_shadow.resolve().no_shadow);
        assert!(!no_shadow.resolve().titlebar_opaque);

        let no_outer_rounding = observed_preferences(&DesktopObservationInputs {
            outer_rounding_available: Some(false),
            ..DesktopObservationInputs::default()
        });
        assert_eq!(no_outer_rounding.outer_rounding, Capability::Unavailable);
        assert!(no_outer_rounding.resolve().outer_square);

        let insufficient_material = observed_preferences(&DesktopObservationInputs {
            material_contrast_sufficient: Some(false),
            ..DesktopObservationInputs::default()
        });
        assert_eq!(
            insufficient_material.titlebar.material_contrast,
            Capability::Unavailable
        );
        assert!(insufficient_material.resolve().titlebar_opaque);
        assert!(insufficient_material.resolve().popup_opaque);
        assert!(!insufficient_material.resolve().no_shadow);
    }

    #[test]
    fn gtk_interface_enum_values_map_to_known_variants() {
        assert_eq!(color_scheme_from_raw(0), GtkColorScheme::Unsupported);
        assert_eq!(color_scheme_from_raw(1), GtkColorScheme::Default);
        assert_eq!(color_scheme_from_raw(2), GtkColorScheme::Dark);
        assert_eq!(color_scheme_from_raw(3), GtkColorScheme::Light);
        assert_eq!(color_scheme_from_raw(99), GtkColorScheme::Default);
        assert_eq!(contrast_from_raw(0), GtkContrast::Unsupported);
        assert_eq!(contrast_from_raw(1), GtkContrast::NoPreference);
        assert_eq!(contrast_from_raw(2), GtkContrast::More);
        assert_eq!(contrast_from_raw(3), GtkContrast::Less);
        assert_eq!(contrast_from_raw(99), GtkContrast::NoPreference);
    }

    fn ordinary_palette_colors() -> ResolvedPaletteColors {
        ResolvedPaletteColors {
            frame: "#F6F5F4".into(),
            base: "#FFFFFF".into(),
            text: "#2E3436".into(),
            selected_bg: "#3584E4".into(),
            selected_fg: "#FFFFFF".into(),
        }
    }

    fn high_contrast_palette_colors() -> ResolvedPaletteColors {
        ResolvedPaletteColors {
            frame: "#FDFDFC".into(),
            base: "#FFFFFF".into(),
            text: "#272C2E".into(),
            selected_bg: "#1B6ACB".into(),
            selected_fg: "#FFFFFF".into(),
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum PaletteSource {
        Host,
        Application,
    }

    struct FakePaletteEnvironment {
        contrast_property: PropertyState,
        theme_name_property: PropertyState,
        host_contrast: Option<i32>,
        host_theme_name: Option<String>,
        contrast: Option<i32>,
        theme_name: Option<String>,
        contrast_source: PaletteSource,
        theme_name_source: PaletteSource,
        colors: ResolvedPaletteColors,
        honor_contrast_write: bool,
        honor_theme_name_write: bool,
        fallback_installed: bool,
        fallback_install_count: usize,
        writes: Vec<String>,
    }

    impl FakePaletteEnvironment {
        fn new(contrast_property: PropertyState, theme_name_property: PropertyState) -> Self {
            Self {
                contrast_property,
                theme_name_property,
                host_contrast: Some(gtk_contrast_raw(GtkContrast::Unsupported)),
                host_theme_name: Some("Adwaita".into()),
                contrast: Some(gtk_contrast_raw(GtkContrast::Unsupported)),
                theme_name: Some("Adwaita".into()),
                contrast_source: PaletteSource::Host,
                theme_name_source: PaletteSource::Host,
                colors: ordinary_palette_colors(),
                honor_contrast_write: true,
                honor_theme_name_write: true,
                fallback_installed: false,
                fallback_install_count: 0,
                writes: Vec::new(),
            }
        }

        fn refresh_colors(&mut self) {
            let contrast_more = self.contrast == Some(gtk_contrast_raw(GtkContrast::More));
            let theme_high_contrast = self
                .theme_name
                .as_deref()
                .is_some_and(theme_name_is_high_contrast);
            self.colors = if contrast_more || theme_high_contrast {
                high_contrast_palette_colors()
            } else {
                ordinary_palette_colors()
            };
        }

        fn host_update_contrast(&mut self, raw: i32) -> bool {
            if self.contrast_source != PaletteSource::Host {
                return false;
            }
            self.host_contrast = Some(raw);
            self.contrast = Some(raw);
            self.refresh_colors();
            true
        }

        fn host_update_theme_name(&mut self, name: &str) -> bool {
            if self.theme_name_source != PaletteSource::Host {
                return false;
            }
            self.host_theme_name = Some(name.to_string());
            self.theme_name = Some(name.to_string());
            self.refresh_colors();
            true
        }

        fn host_state(&self) -> GtkPaletteState {
            GtkPaletteState {
                host_theme_name: self.host_theme_name.clone(),
                host_contrast: self.host_contrast,
                ..GtkPaletteState::default()
            }
        }
    }

    impl PaletteEnvironment for FakePaletteEnvironment {
        fn contrast_property(&self) -> PropertyState {
            self.contrast_property
        }

        fn theme_name_property(&self) -> PropertyState {
            self.theme_name_property
        }

        fn read_contrast(&self) -> Option<i32> {
            self.contrast
        }

        fn read_theme_name(&self) -> Option<String> {
            self.theme_name.clone()
        }

        fn write_contrast(&mut self, raw: i32) {
            self.writes.push(format!("contrast:{raw}"));
            if self.honor_contrast_write {
                self.contrast = Some(raw);
                self.contrast_source = PaletteSource::Application;
                self.refresh_colors();
            }
        }

        fn write_theme_name(&mut self, name: &str) {
            self.writes.push(format!("theme:{name}"));
            if self.honor_theme_name_write {
                self.theme_name = Some(name.to_string());
                self.theme_name_source = PaletteSource::Application;
                self.refresh_colors();
            }
        }

        fn reset_contrast(&mut self) {
            self.writes.push("reset:contrast".into());
            self.contrast_source = PaletteSource::Host;
            self.contrast = self.host_contrast;
            self.refresh_colors();
        }

        fn reset_theme_name(&mut self) {
            self.writes.push("reset:theme".into());
            self.theme_name_source = PaletteSource::Host;
            self.theme_name = self.host_theme_name.clone();
            self.refresh_colors();
        }

        fn resolve_palette(&mut self) -> Option<ResolvedPaletteColors> {
            Some(self.colors.clone())
        }

        fn install_named_color_fallback(&mut self, _state: &mut GtkPaletteState) -> bool {
            self.fallback_install_count += 1;
            if !self.fallback_installed {
                self.fallback_installed = true;
                self.colors = high_contrast_palette_colors();
            }
            true
        }

        fn remove_named_color_fallback(&mut self, _state: &mut GtkPaletteState) {
            if self.fallback_installed {
                self.fallback_installed = false;
                self.refresh_colors();
            }
        }
    }

    #[test]
    fn palette_property_state_distinguishes_absent_and_unwritable_hosts() {
        assert_eq!(classify_property(false, false), PropertyState::Absent);
        assert_eq!(
            classify_property(true, false),
            PropertyState::PresentUnwritable
        );
        assert_eq!(
            classify_property(true, true),
            PropertyState::PresentWritable
        );

        let mut absent =
            FakePaletteEnvironment::new(PropertyState::Absent, PropertyState::PresentWritable);
        let mut state = absent.host_state();
        assert_eq!(
            sync_high_contrast_palette(&mut absent, &mut state, true),
            HighContrastOutcome::SystemThemeName
        );
        assert_eq!(absent.writes, vec!["theme:HighContrast"]);
        assert!(!absent.fallback_installed);
        assert!(absent.colors.meets_high_contrast());

        let mut unwritable = FakePaletteEnvironment::new(
            PropertyState::PresentUnwritable,
            PropertyState::PresentWritable,
        );
        unwritable.honor_theme_name_write = false;
        let mut state = unwritable.host_state();
        assert_eq!(
            sync_high_contrast_palette(&mut unwritable, &mut state, true),
            HighContrastOutcome::NamedColorFallback
        );
        assert_eq!(unwritable.writes, vec!["theme:HighContrast"]);
        assert!(!unwritable
            .writes
            .iter()
            .any(|write| write.starts_with("contrast:")));
        assert!(unwritable.fallback_installed);
        assert!(unwritable.colors.meets_high_contrast());
    }

    #[test]
    fn high_contrast_palette_verifies_resolution_and_restores_on_withdrawal() {
        let mut writable = FakePaletteEnvironment::new(
            PropertyState::PresentWritable,
            PropertyState::PresentWritable,
        );
        let mut state = writable.host_state();
        assert_eq!(
            sync_high_contrast_palette(&mut writable, &mut state, true),
            HighContrastOutcome::SystemContrastProperty
        );
        assert_eq!(writable.writes, vec!["contrast:2"]);
        assert!(!writable.fallback_installed);
        assert!(writable.colors.meets_high_contrast());
        assert_eq!(
            sync_high_contrast_palette(&mut writable, &mut state, true),
            HighContrastOutcome::SystemContrastProperty
        );
        assert_eq!(writable.writes, vec!["contrast:2"]);

        let mut contrast_dropped = FakePaletteEnvironment::new(
            PropertyState::PresentWritable,
            PropertyState::PresentWritable,
        );
        contrast_dropped.honor_contrast_write = false;
        let mut state = contrast_dropped.host_state();
        assert_eq!(
            sync_high_contrast_palette(&mut contrast_dropped, &mut state, true),
            HighContrastOutcome::SystemThemeName
        );
        assert_eq!(
            contrast_dropped.writes,
            vec!["contrast:2", "theme:HighContrast"]
        );
        assert!(!contrast_dropped.fallback_installed);
        assert!(contrast_dropped.colors.meets_high_contrast());

        let mut ignored = FakePaletteEnvironment::new(
            PropertyState::PresentWritable,
            PropertyState::PresentWritable,
        );
        ignored.honor_contrast_write = false;
        ignored.honor_theme_name_write = false;
        let mut state = ignored.host_state();
        assert_eq!(
            sync_high_contrast_palette(&mut ignored, &mut state, true),
            HighContrastOutcome::NamedColorFallback
        );
        assert_eq!(ignored.writes, vec!["contrast:2", "theme:HighContrast"]);
        assert!(ignored.fallback_installed);
        assert!(ignored.colors.meets_high_contrast());
        assert_eq!(ignored.fallback_install_count, 1);

        assert_eq!(
            sync_high_contrast_palette(&mut ignored, &mut state, true),
            HighContrastOutcome::NamedColorFallback
        );
        assert!(ignored.fallback_installed);
        assert!(ignored.colors.meets_high_contrast());

        assert_eq!(
            sync_high_contrast_palette(&mut ignored, &mut state, false),
            HighContrastOutcome::NotNeeded
        );
        assert!(!ignored.fallback_installed);
        assert_eq!(
            ignored.contrast,
            Some(gtk_contrast_raw(GtkContrast::Unsupported))
        );
        assert_eq!(ignored.theme_name.as_deref(), Some("Adwaita"));
        assert!(!ignored.colors.meets_high_contrast());
    }

    #[test]
    fn withdrawing_high_contrast_releases_the_application_palette_override() {
        let mut env = FakePaletteEnvironment::new(
            PropertyState::PresentWritable,
            PropertyState::PresentWritable,
        );
        let mut state = env.host_state();
        assert_eq!(
            sync_high_contrast_palette(&mut env, &mut state, true),
            HighContrastOutcome::SystemContrastProperty
        );
        assert_eq!(env.contrast_source, PaletteSource::Application);
        assert!(env.colors.meets_high_contrast());

        assert_eq!(
            sync_high_contrast_palette(&mut env, &mut state, false),
            HighContrastOutcome::NotNeeded
        );
        assert!(state.applied_contrast.is_none());
        assert_eq!(
            env.writes.last().map(String::as_str),
            Some("reset:contrast")
        );
        assert!(!env.colors.meets_high_contrast());

        env.host_update_contrast(gtk_contrast_raw(GtkContrast::Less));
        assert_eq!(
            env.read_contrast(),
            Some(gtk_contrast_raw(GtkContrast::Less)),
            "withdrawing high contrast must release the application override so a host contrast change is observed"
        );
        assert_eq!(env.contrast_source, PaletteSource::Host);
        let colors = env.resolve_palette().expect("resolved palette");
        assert_eq!(colors.selected_bg, "#3584E4");
        assert!(
            !colors.meets_high_contrast(),
            "the same window must re-resolve the host palette after withdrawal"
        );
    }

    #[test]
    fn withdrawing_high_contrast_releases_the_theme_name_override() {
        let mut env = FakePaletteEnvironment::new(
            PropertyState::PresentWritable,
            PropertyState::PresentWritable,
        );
        env.honor_contrast_write = false;
        let mut state = env.host_state();
        assert_eq!(
            sync_high_contrast_palette(&mut env, &mut state, true),
            HighContrastOutcome::SystemThemeName
        );
        assert_eq!(env.theme_name_source, PaletteSource::Application);

        assert_eq!(
            sync_high_contrast_palette(&mut env, &mut state, false),
            HighContrastOutcome::NotNeeded
        );
        assert!(state.applied_theme_name.is_none());
        assert_eq!(env.writes.last().map(String::as_str), Some("reset:theme"));

        env.host_update_theme_name("Adwaita-dark");
        assert_eq!(
            env.read_theme_name().as_deref(),
            Some("Adwaita-dark"),
            "withdrawing high contrast must release the theme-name override so a host theme change is observed"
        );
        assert_eq!(env.theme_name_source, PaletteSource::Host);
    }

    fn pump_palette_reload() {
        let context = glib::MainContext::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(120);
        while std::time::Instant::now() < deadline {
            while context.pending() {
                let _ = context.iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn palette_sentinels(
        host_contrast: Option<i32>,
        host_theme: Option<&str>,
    ) -> (i32, &'static str) {
        let contrast = if host_contrast == Some(gtk_contrast_raw(GtkContrast::Less)) {
            gtk_contrast_raw(GtkContrast::More)
        } else {
            gtk_contrast_raw(GtkContrast::Less)
        };
        let theme = if host_theme == Some("Adwaita-dark") {
            "Adwaita"
        } else {
            "Adwaita-dark"
        };
        (contrast, theme)
    }

    #[gtk4::test]
    fn withdrawing_high_contrast_resets_the_gtk_palette_source() {
        let settings = gtk4::Settings::default().expect("default GTK settings");
        settings.reset_property("gtk-interface-contrast");
        settings.reset_property("gtk-theme-name");
        pump_palette_reload();
        let host_contrast = gtk_enum_property(&settings, "gtk-interface-contrast");
        let host_theme = gtk_string_property(&settings, "gtk-theme-name");
        assert_eq!(
            gtk_property_state(&settings, "gtk-interface-contrast"),
            PropertyState::PresentWritable,
            "this check requires GTK's writable contrast property"
        );
        let mut state = GtkPaletteState::read(Some(&settings));
        assert_eq!(
            sync_gtk_high_contrast_palette(&settings, &mut state, true),
            HighContrastOutcome::SystemContrastProperty
        );
        pump_palette_reload();
        assert_eq!(
            gtk_enum_property(&settings, "gtk-interface-contrast"),
            Some(gtk_contrast_raw(GtkContrast::More))
        );

        let notified = Rc::new(std::cell::Cell::new(0usize));
        let counter = notified.clone();
        let handler = settings.connect_notify_local(Some("gtk-interface-contrast"), move |_, _| {
            counter.set(counter.get() + 1)
        });
        assert_eq!(
            sync_gtk_high_contrast_palette(&settings, &mut state, false),
            HighContrastOutcome::NotNeeded
        );
        pump_palette_reload();
        settings.disconnect(handler);
        assert!(state.applied_contrast.is_none());
        assert_ne!(
            gtk_enum_property(&settings, "gtk-interface-contrast"),
            Some(gtk_contrast_raw(GtkContrast::More)),
            "withdrawing high contrast must clear the application palette source so GTK resolves the host value"
        );
        assert!(
            notified.get() > 0,
            "resetting the palette source must notify the same window"
        );
        let mut env = GtkPaletteEnvironment::new(&settings);
        let colors = env.resolve_palette().expect("resolved palette");
        assert!(
            !colors.meets_high_contrast(),
            "the window must re-resolve the ordinary palette after the override is released"
        );

        // Leave application sentinels behind and verify cleanup resets both
        // properties to the host source, notifying the same process.
        let (sentinel_contrast, sentinel_theme) =
            palette_sentinels(host_contrast, host_theme.as_deref());
        set_gtk_enum_property(&settings, "gtk-interface-contrast", sentinel_contrast);
        settings.set_property("gtk-theme-name", sentinel_theme);
        pump_palette_reload();
        let contrast_notifies = Rc::new(std::cell::Cell::new(0usize));
        let theme_notifies = Rc::new(std::cell::Cell::new(0usize));
        let contrast_counter = contrast_notifies.clone();
        let theme_counter = theme_notifies.clone();
        let contrast_handler = settings
            .connect_notify_local(Some("gtk-interface-contrast"), move |_, _| {
                contrast_counter.set(contrast_counter.get() + 1)
            });
        let theme_handler = settings.connect_notify_local(Some("gtk-theme-name"), move |_, _| {
            theme_counter.set(theme_counter.get() + 1)
        });
        settings.reset_property("gtk-interface-contrast");
        settings.reset_property("gtk-theme-name");
        pump_palette_reload();
        settings.disconnect(contrast_handler);
        settings.disconnect(theme_handler);
        assert!(
            contrast_notifies.get() > 0 && theme_notifies.get() > 0,
            "released palette properties must still notify the same window"
        );
        assert_eq!(
            gtk_enum_property(&settings, "gtk-interface-contrast"),
            host_contrast,
            "cleanup must leave the palette at the host contrast value"
        );
        assert_eq!(
            gtk_string_property(&settings, "gtk-theme-name"),
            host_theme,
            "cleanup must leave the palette at the host theme name"
        );
    }
}
