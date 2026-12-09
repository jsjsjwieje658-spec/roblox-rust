fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match rbx_tool::cli::run_cli(args) {
        Ok(out) => println!("{out}"),
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(2);
        }
    }
}
