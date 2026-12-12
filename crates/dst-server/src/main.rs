fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(dst_server::tools::run_cli(std::env::args_os()))
}
