use sb_server::args::{ServerArgs, SERVER_USAGE};
use sb_server::server::Server;
use std::io::Write;
use std::process::ExitCode;

fn main() -> ExitCode {
    let words: Vec<String> = std::env::args().skip(1).collect();
    if words.iter().any(|word| word == "--help") {
        println!("{SERVER_USAGE}");
        return ExitCode::SUCCESS;
    }
    let args = match ServerArgs::parse(words) {
        Ok(args) => args,
        Err(why) => {
            eprintln!("sb-server: {why}\n\n{SERVER_USAGE}");
            return ExitCode::from(2);
        }
    };
    let result = Server::start(&args).and_then(|server| {
        // For scripts, which may have asked for port 0. Nobody has to be listening.
        let _ = writeln!(std::io::stdout(), "listening on {}", server.address());
        server.run()
    });
    match result {
        Ok(()) => eprintln!("sb-server: the network threads are gone"),
        Err(e) => eprintln!("sb-server: {e}"),
    }
    ExitCode::FAILURE
}
