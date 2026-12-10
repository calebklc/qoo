//! `qoo completions <SHELL>`: static completion scripts via clap_complete.
//! Dynamic (context-aware) candidates are intentionally not enabled: the
//! `unstable-dynamic` API is not pinned-stable against clap 4.6, and static
//! scripts already complete every command, flag and value-enum.

use clap::CommandFactory;
use clap_complete::Shell;

use super::error::CliError;

pub fn run(shell: Shell) -> Result<(), CliError> {
    let mut cmd = super::Cli::command();
    let mut buf: Vec<u8> = Vec::new();
    clap_complete::generate(shell, &mut cmd, "qoo", &mut buf);
    use std::io::Write;
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    // A closed downstream pipe (e.g. `| head`) is not an error.
    match lock.write_all(&buf) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        Err(e) => Err(CliError::new(format!("write completions: {e}"))),
    }
}
