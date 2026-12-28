//! `marketvault`: the command line over [`marketvault::cli`].

use std::process::ExitCode;

use marketvault::cli::{parse, refused, run};

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().collect();
    let (out, err) = (&mut std::io::stdout(), &mut std::io::stderr());
    ExitCode::from(match parse(&argv) {
        Ok(cli) => run(&cli, &argv, out, err),
        Err(why) => refused(&why, &argv, out, err),
    })
}
