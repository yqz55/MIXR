#[cfg(unix)]
mod relay;
#[cfg(windows)]
mod windows;
fn main() -> std::process::ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() == 1 && args[0] == "version" {
        println!("{}", serde_json::json!({"module":"MIXR.Network","abi":"1"}));
        return std::process::ExitCode::SUCCESS;
    }
    #[cfg(windows)]
    let result = args.len() == 1 && args[0] == "service" && windows::dispatch().is_ok();
    #[cfg(unix)]
    let result = args.len() == 2 && args[0] == "relay" && relay::run(args[1].as_ref()).is_ok();
    if result {
        std::process::ExitCode::SUCCESS
    } else {
        eprintln!("MIXR network could not start. Check service configuration.");
        std::process::ExitCode::FAILURE
    }
}
