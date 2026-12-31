fn main() {
    env_logger::init();
    rustyview::run(std::env::args().nth(1).map(std::path::PathBuf::from));
}
