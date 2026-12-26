const RELEASE: bool = matches!(option_env!("DIM_RELEASE_BUILD"), Some(value) if !value.is_empty());

fn main() {
    #[cfg(windows)]
    dim_agent_capabilities::host_platform::maybe_run_windows_sandbox_helper();
    #[cfg(target_os = "macos")]
    dim_agent_capabilities::workspace_tools::files::install_process_umask();
    dim_agent_capabilities::build::install(None, None, RELEASE);
    #[cfg(target_os = "linux")]
    unsafe {
        unsafe extern "C" {
            fn mallopt(param: i32, value: i32) -> i32;
        }
        mallopt(-3, 64 * 1024);
        mallopt(-8, 1);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("endpoint") {
        if let Err(error) = dim_app_server::endpoint::run_cli(args.into_iter().skip(1)) {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
        return;
    }
    if let Err(error) = dim_app_server::cli::process_entry(args, None, |_| {}, || Ok(())) {
        eprintln!("Error: {error}");
        std::process::exit(1);
    }
}
