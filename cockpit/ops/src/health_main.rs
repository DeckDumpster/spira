//! `health once [rows [cols]]` — see `cockpit_ops::health`.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match cockpit_ops::health::run(&args) {
        Ok(text) => println!("{text}"),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}
