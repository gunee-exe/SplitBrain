//! `splitbrain`: hunt, shrink, replay and measure from the command line.
mod args;
mod commands;
mod finding;
mod terminal;

use args::Request;
use std::process::ExitCode;

fn main() -> ExitCode {
    let done = match args::parse(std::env::args().skip(1)) {
        Ok(Request::Show(text)) => {
            terminal::say(&text);
            Ok(true)
        }
        Ok(Request::Do(command, options)) => commands::execute(command, &options),
        Err(message) => Err(message),
    };
    match done {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(message) => {
            eprintln!("splitbrain: {message}");
            ExitCode::from(2)
        }
    }
}
