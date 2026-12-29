use clap::{ArgAction, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;
use std::process;
use wire::engine::{run_from, run_ls, run_trace};
use wire::format::{format_from_text, format_ls_text, format_trace_text};
use wire::model::ContractKind;

#[derive(Parser, Debug)]
#[command(
    name = "wire",
    version,
    about = "Zero-index cross-boundary polyglot contract tracer"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Trace a contract anchor (route, topic, table, env/config, or DI interface) across roots
    Trace {
        /// Contract anchor to trace (e.g. /api/v1/orders/{id}, payments.settled, orders, DATABASE_URL)
        anchor: String,
        /// Root directory to scan (repeatable; defaults to current directory)
        #[arg(long = "root", value_name = "PATH", action = ArgAction::Append)]
        roots: Vec<PathBuf>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
        /// Maximum output size in bytes for compact text output
        #[arg(long = "budget-bytes", default_value_t = 4096)]
        budget_bytes: usize,
        /// Disable byte-budget truncation
        #[arg(long)]
        full: bool,
    },
    /// Extract the contract anchor at <file:line> and trace both sides
    From {
        /// Source location in <file:line> format
        location: String,
        /// Root directory to scan (repeatable; defaults to current directory)
        #[arg(long = "root", value_name = "PATH", action = ArgAction::Append)]
        roots: Vec<PathBuf>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
        /// Maximum output size in bytes for compact text output
        #[arg(long = "budget-bytes", default_value_t = 4096)]
        budget_bytes: usize,
        /// Disable byte-budget truncation
        #[arg(long)]
        full: bool,
    },
    /// List all discovered contracts and flag single-sided [ORPHAN] contracts
    Ls {
        /// Filter contracts by kind
        #[arg(long, value_enum, default_value_t = KindFilter::All)]
        kind: KindFilter,
        /// Root directory to scan (repeatable; defaults to current directory)
        #[arg(long = "root", value_name = "PATH", action = ArgAction::Append)]
        roots: Vec<PathBuf>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
        /// Maximum output size in bytes for compact text output
        #[arg(long = "budget-bytes", default_value_t = 4096)]
        budget_bytes: usize,
        /// Disable byte-budget truncation
        #[arg(long)]
        full: bool,
    },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
enum KindFilter {
    Route,
    Topic,
    Table,
    Env,
    All,
}

impl KindFilter {
    fn to_contract_kind(self) -> Option<ContractKind> {
        match self {
            KindFilter::Route => Some(ContractKind::Route),
            KindFilter::Topic => Some(ContractKind::Topic),
            KindFilter::Table => Some(ContractKind::Table),
            KindFilter::Env => Some(ContractKind::Env),
            KindFilter::All => None,
        }
    }
}

fn default_roots(roots: Vec<PathBuf>) -> Vec<PathBuf> {
    if roots.is_empty() {
        vec![PathBuf::from(".")]
    } else {
        roots
    }
}

fn main() {
    let cli = Cli::parse();

    match cli.command {
        Commands::Trace {
            anchor,
            roots,
            json,
            budget_bytes,
            full,
        } => {
            let roots = default_roots(roots);
            let res = run_trace(&anchor, &roots);
            if json {
                println!("{}", serde_json::to_string_pretty(&res).unwrap());
            } else {
                print!("{}", format_trace_text(&res, budget_bytes, full));
            }
        }
        Commands::From {
            location,
            roots,
            json,
            budget_bytes,
            full,
        } => {
            let roots = default_roots(roots);
            match run_from(&location, &roots) {
                Ok(res) => {
                    if json {
                        println!("{}", serde_json::to_string_pretty(&res).unwrap());
                    } else {
                        print!("{}", format_from_text(&res, budget_bytes, full));
                    }
                }
                Err(err) => {
                    eprintln!("error: {}", err);
                    process::exit(1);
                }
            }
        }
        Commands::Ls {
            kind,
            roots,
            json,
            budget_bytes,
            full,
        } => {
            let roots = default_roots(roots);
            let res = run_ls(kind.to_contract_kind(), &roots);
            if json {
                println!("{}", serde_json::to_string_pretty(&res).unwrap());
            } else {
                print!("{}", format_ls_text(&res, budget_bytes, full));
            }
        }
    }
}
