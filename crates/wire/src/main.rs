use clap::{ArgAction, Parser, Subcommand, ValueEnum};
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use wire::engine::{run_from, run_ls, run_trace_with_kind};
use wire::format::{format_from_text, format_ls_text, format_trace_text};
use wire::model::ContractKind;
use wire::walker::validate_roots;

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

const FRAMEWORKS: &str = "\
Routes are read from these servers:
  Java, Kotlin  Spring MVC, WebFlux, Micronaut, JAX-RS, Ktor
  Python        FastAPI, Starlette, Flask, Django, DRF, aiohttp
  JS, TS        Express, Koa, Hono, Fastify, NestJS, Next.js, SvelteKit
  Go            net/http, gin, echo, chi, fiber, gorilla/mux
  Rust          axum, actix-web, Rocket
Others (Tornado, Bottle, Litestar, Javalin, Spark ...) give neither a row nor an unresolved line.";

#[derive(Subcommand, Debug)]
enum Commands {
    /// Trace a contract anchor (route, topic, table, env/config, or DI interface) across roots
    Trace {
        /// Contract anchor to trace (e.g. /api/v1/orders/{id}, payments.settled, orders, DATABASE_URL)
        anchor: String,
        /// Restrict trace to a specific contract kind
        #[arg(long, value_enum)]
        kind: Option<TraceKindArg>,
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
    /// List all discovered contracts and flag single-sided [ORPHAN] and third-party [EXTERNAL] contracts
    #[command(after_help = FRAMEWORKS)]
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
enum TraceKindArg {
    Route,
    Topic,
    Table,
    Env,
    Di,
}

impl TraceKindArg {
    fn to_contract_kind(self) -> ContractKind {
        match self {
            TraceKindArg::Route => ContractKind::Route,
            TraceKindArg::Topic => ContractKind::Topic,
            TraceKindArg::Table => ContractKind::Table,
            TraceKindArg::Env => ContractKind::Env,
            TraceKindArg::Di => ContractKind::Di,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
enum KindFilter {
    Route,
    Topic,
    Table,
    Env,
    Di,
    All,
}

impl KindFilter {
    fn to_contract_kind(self) -> Option<ContractKind> {
        match self {
            KindFilter::Route => Some(ContractKind::Route),
            KindFilter::Topic => Some(ContractKind::Topic),
            KindFilter::Table => Some(ContractKind::Table),
            KindFilter::Env => Some(ContractKind::Env),
            KindFilter::Di => Some(ContractKind::Di),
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

fn write_stdout(output: &str, trailing_newline: bool) -> ExitCode {
    let mut stdout = io::stdout().lock();
    let res = if trailing_newline {
        writeln!(stdout, "{}", output)
    } else {
        write!(stdout, "{}", output)
    };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(err) => {
            let _ = writeln!(io::stderr().lock(), "error: {}", err);
            ExitCode::FAILURE
        }
    }
}

fn write_json<T: serde::Serialize>(val: &T) -> ExitCode {
    match serde_json::to_string_pretty(val) {
        Ok(json_str) => write_stdout(&json_str, true),
        Err(err) => {
            let _ = writeln!(
                io::stderr().lock(),
                "error: failed to serialize JSON: {}",
                err
            );
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    redact::quiet_panics();
    let cli = Cli::parse();

    match cli.command {
        Commands::Trace {
            anchor,
            kind,
            roots,
            json,
            budget_bytes,
            full,
        } => {
            let roots = default_roots(roots);
            if let Err(err) = validate_roots(&roots) {
                let _ = writeln!(io::stderr().lock(), "error: {}", err);
                return ExitCode::from(2);
            }
            let res =
                run_trace_with_kind(&anchor, kind.map(TraceKindArg::to_contract_kind), &roots);
            if json {
                write_json(&res)
            } else {
                write_stdout(&format_trace_text(&res, budget_bytes, full), false)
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
            if let Err(err) = validate_roots(&roots) {
                let _ = writeln!(io::stderr().lock(), "error: {}", err);
                return ExitCode::from(2);
            }
            match run_from(&location, &roots) {
                Ok(res) => {
                    if json {
                        write_json(&res)
                    } else {
                        write_stdout(&format_from_text(&res, budget_bytes, full), false)
                    }
                }
                Err(err) => {
                    let _ = writeln!(io::stderr().lock(), "error: {}", err);
                    ExitCode::FAILURE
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
            if let Err(err) = validate_roots(&roots) {
                let _ = writeln!(io::stderr().lock(), "error: {}", err);
                return ExitCode::from(2);
            }
            let res = run_ls(kind.to_contract_kind(), &roots);
            if json {
                write_json(&res)
            } else {
                write_stdout(&format_ls_text(&res, budget_bytes, full), false)
            }
        }
    }
}
