fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let _run = spira_store::askers::begin("round-vm", false);
    std::process::exit(round_vm::telemetry::metered(&args, || {
        round_vm::cli::no_panic(|| round_vm::cli::main_with(args.clone()))
    }));
}
