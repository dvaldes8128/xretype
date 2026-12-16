use clap::Parser;

fn main() {
    // Stamp before anything else: `session key` events are ordered by when
    // xremap launched them.
    xretype::daemon::mark_process_start();
    let cli = xretype::cli::Cli::parse();

    if let Err(error) = xretype::run(cli) {
        eprintln!("xretype: {error:#}");
        std::process::exit(1);
    }
}
