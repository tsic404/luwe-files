use std::path::PathBuf;

use luwe_files::ui::UiOptions;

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
  --self-check             Run built-in interaction checks and exit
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

fn main() {
    let mut options = UiOptions::default();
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
    luwe_files::ui::run(options);
}
