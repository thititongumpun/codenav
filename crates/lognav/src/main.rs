use clap::Parser;
use lognav::cli::Cli;
use std::io::{self, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    redact::quiet_panics();
    let cli = Cli::parse();
    match lognav::run(cli) {
        Ok(output) => {
            let stdout = io::stdout();
            let mut handle = stdout.lock();
            if let Err(e) = handle.write_all(output.as_bytes()) {
                if e.kind() == io::ErrorKind::BrokenPipe {
                    return ExitCode::SUCCESS;
                }
                let _ = writeln!(io::stderr(), "lognav: write error: {e}");
                return ExitCode::from(1);
            }
            if !output.is_empty() && !output.ends_with('\n') {
                if let Err(e) = handle.write_all(b"\n") {
                    if e.kind() == io::ErrorKind::BrokenPipe {
                        return ExitCode::SUCCESS;
                    }
                }
            }
            ExitCode::SUCCESS
        }
        Err((code, msg)) => {
            let _ = writeln!(io::stderr(), "lognav: {msg}");
            ExitCode::from(code as u8)
        }
    }
}
