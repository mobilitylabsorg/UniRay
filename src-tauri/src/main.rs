// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

const HELP: &str = "\
Usage: uniray [OPTIONS] [uniray://LINK]

Options:
  -V, --version   print the version and exit
  -h, --help      print this help and exit

A uniray:// link (connect, disconnect, toggle, import-sub?url=...) is handed
to the running instance, or opens the app with it.";

/// `--version` and `--help` are answered before anything of the GUI starts:
/// no window, no single-instance lock, no uniray:// handler registration.
/// Only a lone flag counts, so a uniray:// link passed as the argument (and
/// whatever the toolkit adds) reaches the app untouched.
fn answer_cli() -> bool {
    let mut args = std::env::args().skip(1);
    match (args.next().as_deref(), args.next()) {
        (Some("--version" | "-V"), None) => println!("UniRay {}", env!("CARGO_PKG_VERSION")),
        (Some("--help" | "-h"), None) => println!("{HELP}"),
        _ => return false,
    }
    true
}

fn main() {
    if answer_cli() {
        return;
    }
    uniray_lib::run()
}
