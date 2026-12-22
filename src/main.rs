use std::path::PathBuf;

use luwe_files::ui::{Capability, PresentationPreferences, ThemePreference, UiOptions};

const USAGE: &str = "\
Usage: luwe-files [OPTIONS]

Options:
  --path <directory>       Start in this directory
  --width <pixels>         Window width (default 1120)
  --height <pixels>        Window height (default 700)
  --config-root <dir>      User configuration root
  --user <id>              User identifier for preferences and bookmarks
  --home <dir>             Home directory for labels, bookmarks and trash
  --demo <name>            Load a deterministic fixture for visual checks
  --exit-after-ms <ms>     Close automatically after the given delay
  --theme <light|dark>     Application color theme (default light)
  --high-contrast          Use the system high-contrast palette and geometry
  --reduced-transparency   Use opaque solid surfaces without shadows
  --no-compositing         Treat the compositor as unavailable for material effects
  --no-blur                Disable backdrop blur while keeping available shadows
  --no-shadow              Disable shadows while keeping available blur
  --no-outer-rounding      Draw a square outer frame with a 1 px solid border
  --material-contrast-insufficient
                           Use opaque solids where material contrast is too low
  --fixture-capabilities <spec>
                           Explicitly inject decorative capabilities for fixture
                           evidence: comma-separated key=available|unavailable|unknown
                           with keys all, blur, titlebar.blur, popup.blur,
                           material_contrast, titlebar.material_contrast,
                           popup.material_contrast, shadow, outer_rounding
  --self-check             Run built-in interaction checks and exit
  --print-presentation     Read desktop presentation and exit (use alone)
  -h, --help               Print this help";

fn next_value(args: &mut impl Iterator<Item = String>, flag: &str) -> String {
    match args.next() {
        Some(value) => value,
        None => {
            eprintln!("missing value for {flag}");
            std::process::exit(2);
        }
    }
}

fn parse_number<T: std::str::FromStr>(args: &mut impl Iterator<Item = String>, flag: &str) -> T {
    let value = next_value(args, flag);
    match value.parse() {
        Ok(parsed) => parsed,
        Err(_) => {
            eprintln!("invalid value for {flag}: {value}");
            std::process::exit(2);
        }
    }
}

fn parse_capability(value: &str) -> Option<Capability> {
    match value {
        "available" => Some(Capability::Available),
        "unavailable" => Some(Capability::Unavailable),
        "unknown" => Some(Capability::Unknown),
        _ => None,
    }
}

fn apply_capability_spec(preferences: &mut PresentationPreferences, spec: &str) {
    for entry in spec.split(',').filter(|entry| !entry.trim().is_empty()) {
        let Some((key, value)) = entry.split_once('=') else {
            eprintln!("invalid capability entry: {entry}");
            std::process::exit(2);
        };
        let key = key.trim();
        let Some(capability) = parse_capability(value.trim()) else {
            eprintln!("invalid capability value for {key}: {value}");
            std::process::exit(2);
        };
        match key {
            "all" => {
                preferences.titlebar.blur = capability;
                preferences.titlebar.material_contrast = capability;
                preferences.popup.blur = capability;
                preferences.popup.material_contrast = capability;
                preferences.shadow = capability;
                preferences.outer_rounding = capability;
            }
            "blur" => {
                preferences.titlebar.blur = capability;
                preferences.popup.blur = capability;
            }
            "titlebar.blur" => preferences.titlebar.blur = capability,
            "popup.blur" => preferences.popup.blur = capability,
            "material_contrast" => {
                preferences.titlebar.material_contrast = capability;
                preferences.popup.material_contrast = capability;
            }
            "titlebar.material_contrast" => {
                preferences.titlebar.material_contrast = capability;
            }
            "popup.material_contrast" => {
                preferences.popup.material_contrast = capability;
            }
            "shadow" => preferences.shadow = capability,
            "outer_rounding" => preferences.outer_rounding = capability,
            other => {
                eprintln!("unknown capability key: {other}");
                std::process::exit(2);
            }
        }
    }
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--print-presentation") {
        if std::env::args().len() != 2 {
            eprintln!("--print-presentation must be used alone");
            std::process::exit(2);
        }
        if let Err(error) = luwe_files::ui::print_presentation() {
            eprintln!("desktop presentation unavailable: {error}");
            std::process::exit(1);
        }
        return;
    }
    let mut options = UiOptions::default();
    let mut explicit_presentation = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--path" => {
                options.initial_path = Some(PathBuf::from(next_value(&mut args, &arg)));
            }
            "--width" => {
                options.width = parse_number(&mut args, &arg);
            }
            "--height" => {
                options.height = parse_number(&mut args, &arg);
            }
            "--config-root" => {
                options.config_root = Some(PathBuf::from(next_value(&mut args, &arg)));
            }
            "--user" => {
                options.user_id = Some(next_value(&mut args, &arg));
            }
            "--home" => {
                options.home = Some(PathBuf::from(next_value(&mut args, &arg)));
            }
            "--demo" => {
                options.demo = Some(next_value(&mut args, &arg));
            }
            "--exit-after-ms" => {
                options.exit_after_ms = Some(parse_number(&mut args, &arg));
            }
            "--theme" => {
                explicit_presentation = true;
                let value = next_value(&mut args, &arg);
                options.presentation.theme = match value.as_str() {
                    "light" => ThemePreference::Light,
                    "dark" => ThemePreference::Dark,
                    other => {
                        eprintln!("invalid value for --theme: {other} (expected light or dark)");
                        std::process::exit(2);
                    }
                };
            }
            "--high-contrast" => {
                explicit_presentation = true;
                options.presentation.high_contrast = true;
            }
            "--reduced-transparency" => {
                explicit_presentation = true;
                options.presentation.reduced_transparency = true;
            }
            "--no-compositing" => {
                explicit_presentation = true;
                options.presentation.no_compositing = true;
            }
            "--no-blur" => {
                explicit_presentation = true;
                options.presentation.titlebar.blur = Capability::Unavailable;
                options.presentation.popup.blur = Capability::Unavailable;
            }
            "--no-shadow" => {
                explicit_presentation = true;
                options.presentation.shadow = Capability::Unavailable;
            }
            "--no-outer-rounding" => {
                explicit_presentation = true;
                options.presentation.outer_rounding = Capability::Unavailable;
            }
            "--material-contrast-insufficient" => {
                explicit_presentation = true;
                options.presentation.titlebar.material_contrast = Capability::Unavailable;
                options.presentation.popup.material_contrast = Capability::Unavailable;
            }
            "--fixture-capabilities" => {
                explicit_presentation = true;
                let spec = next_value(&mut args, &arg);
                apply_capability_spec(&mut options.presentation, &spec);
            }
            "--self-check" => {
                options.self_check = true;
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return;
            }
            other => {
                eprintln!("unknown argument: {other}\n{USAGE}");
                std::process::exit(2);
            }
        }
    }
    if options.width < 320 || options.height < 320 {
        eprintln!("window dimensions must be at least 320x320");
        std::process::exit(2);
    }
    if options.presentation.high_contrast && std::env::var_os("GTK_THEME").is_none() {
        std::env::set_var("GTK_THEME", "HighContrast");
    }
    if options.demo.is_some() || options.self_check || explicit_presentation {
        options.observe_desktop = false;
    }
    luwe_files::ui::run(options);
}
