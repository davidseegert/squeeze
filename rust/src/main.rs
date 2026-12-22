fn main() {
    if let Some(code) = squeeze::cli::maybe_run(std::env::args().skip(1).collect()) {
        std::process::exit(code);
    }
    squeeze::app::run();
}
