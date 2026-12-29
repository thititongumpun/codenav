pub mod archive;
pub mod budget;
pub mod cli;
pub mod cmd_map;
pub mod cmd_q;
pub mod cmd_show;
pub mod debloat;
pub mod detect;
pub mod framer;
pub mod model;
pub mod redact;
pub mod signal;
pub mod timestamp;
pub mod where_expr;

use cli::{Cli, Command};

pub fn run(cli: Cli) -> Result<String, (i32, String)> {
    match &cli.command {
        Command::Map(args) => cmd_map::run_map(args, &cli.global),
        Command::Q(args) => cmd_q::run_q(args, &cli.global),
        Command::Show(args) => cmd_show::run_show(args, &cli.global),
    }
}
