fn main() -> eframe::Result {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|arg| arg == "--acp") {
        baudet_app::acp::cli_main(args);
        return Ok(());
    }

    match Startup::from_env() {
        Ok(startup) => baudet_ui::run_from(startup),
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    }
}

use baudet_ui::Startup;
