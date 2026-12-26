fn main() {
    #[cfg(windows)]
    dim_agent_capabilities::host_platform::maybe_run_windows_sandbox_helper();
    if let Err(error) = dim_endpoint::run_cli(std::env::args().skip(1)) {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}
