use std::process::ExitCode;

fn main() -> ExitCode {
    let mut argv = std::env::args_os().skip(1).peekable();
    if argv.peek().is_some_and(|a| a == "__keeper") {
        tarae::keeper::main();
    }
    tarae::cli::main(argv.map(|a| a.to_string_lossy().into_owned()).collect())
}
