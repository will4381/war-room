//! `war`: the headless War Room client. See `docs/cli.md`.

mod args;
mod commands;
mod input;
mod launch;
mod output;
mod people;
mod render;
mod session;
mod update;

use args::Cli;
use clap::Parser;
use output::Error;
use std::process::ExitCode;

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => return usage(&e),
    };
    // The streams always print JSON, so their errors do too.
    let json = cli.global.json
        || matches!(
            cli.command,
            Some(
                args::Cmd::Watch(_)
                    | args::Cmd::Inbox { wait: true, .. }
                    | args::Cmd::Agent(args::AgentCmd::Wake(_))
            )
        );
    match commands::run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            e.report(json);
            ExitCode::from(e.code.exit())
        }
    }
}

/// `--json` has to work for invalid arguments as well, when there is no parsed command line to ask.
fn usage(e: &clap::Error) -> ExitCode {
    let json = std::env::args_os()
        .take_while(|a| a != "--")
        .any(|a| a == "--json")
        || std::env::var("WAR_JSON")
            .is_ok_and(|v| !matches!(&*v, "" | "0" | "false" | "no" | "off"));
    if e.use_stderr() && json {
        let message = e.render().to_string();
        let error = Error::usage(message.trim_start_matches("error: ").trim_end());
        error.report(true);
    } else {
        // Help and version go to stdout. A closed pipe is not worth an error.
        let _ = e.print();
    }
    ExitCode::from(e.exit_code() as u8)
}
