use clap::{Args, Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "lognav",
    version,
    about = "Zero-index streaming log & record navigator for AI coding agents",
    disable_help_subcommand = true
)]
pub struct Cli {
    #[command(flatten)]
    pub global: GlobalOpts,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Clone, Args)]
pub struct GlobalOpts {
    /// Maximum output bytes (default: 4096; ignored when --full is set)
    #[arg(long = "budget-bytes", global = true, default_value_t = 4096)]
    pub budget_bytes: usize,

    /// Disable output byte cap and smart de-bloat
    #[arg(long, global = true, default_value_t = false)]
    pub full: bool,

    /// Emit valid JSON output (respects --budget-bytes unless --full)
    #[arg(long, global = true, default_value_t = false)]
    pub json: bool,

    /// Show secrets; only works when a person runs lognav in a terminal
    #[arg(long = "no-redact", global = true, default_value_t = false)]
    pub no_redact: bool,

    /// Opt-in PII redaction (IP, MAC, email, GPS)
    #[arg(long = "redact-pii", global = true, default_value_t = false)]
    pub redact_pii: bool,
}

impl GlobalOpts {
    pub fn effective_budget(&self) -> Option<usize> {
        if self.full {
            None
        } else {
            Some(self.budget_bytes)
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Summarize streams, time health, error/warning signals, and volume shapes
    #[command(visible_alias = "scan")]
    Map(MapArgs),

    /// Query, filter, slice around an anchor, or track state changes across logs
    #[command(visible_alias = "slice")]
    Q(QueryArgs),

    /// Inspect an exact record by deterministic handle (path#row, path:line, zip!member:line)
    Show(ShowArgs),
}

#[derive(Debug, Clone, Args)]
pub struct MapArgs {
    /// Files, directories, archives, or '-' for stdin
    #[arg(required = true)]
    pub paths: Vec<String>,

    /// Comma-separated fields to group volume shapes by (auto-detected if omitted)
    #[arg(long)]
    pub by: Option<String>,

    /// Minimum severity level for signals (F, E, W, I, D; default: W)
    #[arg(long = "min-level")]
    pub min_level: Option<String>,

    /// Skip the first N signal clusters when displaying signals
    #[arg(long, default_value_t = 0)]
    pub skip: usize,

    /// Time gap threshold in seconds (default: 300)
    #[arg(long = "gap-sec", default_value_t = 300)]
    pub gap_sec: u64,

    /// Disable stream deduplication across loose files and archives
    #[arg(long = "no-dedupe", default_value_t = false)]
    pub no_dedupe: bool,
}

#[derive(Debug, Clone, Args)]
pub struct QueryArgs {
    /// Optional regex pattern followed by one or more paths (files, dirs, archives, or '-')
    #[arg(required = true)]
    pub args: Vec<String>,

    /// Explicit regex pattern (use when pattern matches an existing filename)
    #[arg(short = 'e', long = "pattern")]
    pub pattern: Option<String>,

    /// Structured filter expression (repeatable): field=val, !=, >=, <=, >, <, ~, !~
    #[arg(short = 'w', long = "where")]
    pub where_exprs: Vec<String>,

    /// Minimum severity level (F, E, W, I, D)
    #[arg(long = "min-level")]
    pub min_level: Option<String>,

    /// Include records at or after this time (epoch, ISO-8601, or as written in the log)
    #[arg(long)]
    pub since: Option<String>,

    /// Include records at or before this time (epoch, ISO-8601, or as written in the log)
    #[arg(long)]
    pub until: Option<String>,

    /// Slice around an anchor (handle, timestamp, or regex pattern)
    #[arg(long)]
    pub around: Option<String>,

    /// Window size for --around (e.g. 5s, 500ms, 2m, 10r)
    #[arg(long)]
    pub window: Option<String>,

    /// Mute top high-frequency repetitive templates/events in the slice
    #[arg(long = "no-noise", default_value_t = false)]
    pub no_noise: bool,

    /// Emit rows where the given field's value changed + flap summary
    #[arg(long)]
    pub changes: Option<String>,

    /// Comma-separated list of fields to project
    #[arg(long)]
    pub fields: Option<String>,

    /// Print only match counts
    #[arg(long, default_value_t = false)]
    pub count: bool,

    /// Maximum number of matching records to output
    #[arg(long)]
    pub limit: Option<usize>,

    /// Disable stream deduplication across loose files and archives
    #[arg(long = "no-dedupe", default_value_t = false)]
    pub no_dedupe: bool,
}

#[derive(Debug, Clone, Args)]
pub struct ShowArgs {
    /// Record handle: path#row, path:line, or archive.zip!member[!nested.gz]#row|:line
    pub handle: String,

    /// Paths that were given to map/q, when the handle is relative to them
    pub paths: Vec<String>,

    /// Inspect a single field in full (useful for shrunk fat fields)
    #[arg(long)]
    pub field: Option<String>,

    /// Show +/- N neighboring records around the target handle
    #[arg(long, default_value_t = 0)]
    pub around: usize,
}
