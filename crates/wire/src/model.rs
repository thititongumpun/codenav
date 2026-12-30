use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Role {
    Serve,
    Call,
    Produce,
    Consume,
    /// Creates or binds a queue; neither side of a topic.
    Declare,
    TableDef,
    Query,
    Cdc,
    ConfigDef,
    ConfigRead,
    DiImpl,
}

impl Role {
    pub fn as_tag(self) -> &'static str {
        match self {
            Role::Serve => "SERVE",
            Role::Call => "CALL",
            Role::Produce => "PRODUCE",
            Role::Consume => "CONSUME",
            Role::Declare => "DECLARE",
            Role::TableDef => "TABLE_DEF",
            Role::Query => "QUERY",
            Role::Cdc => "CDC",
            Role::ConfigDef => "CONFIG_DEF",
            Role::ConfigRead => "CONFIG_READ",
            Role::DiImpl => "DI_IMPL",
        }
    }

    pub fn bracketed(self) -> String {
        format!("[{}]", self.as_tag())
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_tag())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContractKind {
    Route,
    Topic,
    Table,
    Env,
    Di,
}

impl ContractKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ContractKind::Route => "route",
            ContractKind::Topic => "topic",
            ContractKind::Table => "table",
            ContractKind::Env => "env",
            ContractKind::Di => "di",
        }
    }
}

impl fmt::Display for ContractKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    Java,
    Kotlin,
    Python,
    TypeScript,
    JavaScript,
    Go,
    Rust,
    Yaml,
    Toml,
    Properties,
    Env,
    Sql,
    Json,
    Dockerfile,
}

impl Lang {
    pub fn short(self) -> &'static str {
        match self {
            Lang::Java => "java",
            Lang::Kotlin => "kt",
            Lang::Python => "py",
            Lang::TypeScript => "ts",
            Lang::JavaScript => "js",
            Lang::Go => "go",
            Lang::Rust => "rs",
            Lang::Yaml => "yaml",
            Lang::Toml => "toml",
            Lang::Properties => "prop",
            Lang::Env => "env",
            Lang::Sql => "sql",
            Lang::Json => "json",
            Lang::Dockerfile => "docker",
        }
    }
}

impl fmt::Display for Lang {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.short())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hit {
    pub role: Role,
    pub kind: ContractKind,
    pub anchor: String,
    pub raw_anchor: String,
    pub lang: Lang,
    pub file: String,
    pub line: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    pub snippet: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    /// `host[:port]` of a `CALL` whose URL is absolute once constants and config are resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// `GET`, `POST` ... of a route; empty when any verb is possible or it is not known.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verbs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnresolvedHit {
    pub role_hint: Role,
    pub kind: ContractKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partial_anchor: Option<String>,
    pub lang: Lang,
    pub file: String,
    pub line: usize,
    pub reason: String,
    pub snippet: String,
    /// See [`Hit::verbs`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verbs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceResult {
    pub query: String,
    pub normalized: String,
    pub kind: Option<ContractKind>,
    pub hits: Vec<Hit>,
    pub unresolved: Vec<UnresolvedHit>,
    /// Sites of the same path left out because they use another HTTP verb than the query.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub other_verbs: usize,
    /// Source files over the size limit, not read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedAnchor {
    pub kind: ContractKind,
    pub anchor: String,
    pub raw_anchor: String,
    pub role: Role,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    /// Set when the anchor is on another line than the one asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FromResult {
    pub source_file: String,
    pub source_line: usize,
    pub extracted: Vec<ExtractedAnchor>,
    /// Contract sites on the line itself whose name is not known.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unresolved: Vec<UnresolvedHit>,
    pub traces: Vec<TraceResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContractSummary {
    pub kind: ContractKind,
    pub anchor: String,
    pub roles: BTreeMap<String, usize>,
    /// This repo should own the other side of the contract and does not.
    pub orphan: bool,
    /// The other side belongs to a third party, the OS/CI runtime, or a system catalog.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub external: bool,
    /// Where the other side of an orphan may be, below a base URL that is only known at run time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    pub hits: Vec<Hit>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LsResult {
    pub contracts: Vec<ContractSummary>,
    /// Settings such as `jobs.build.runs-on` that nothing in the roots reads; not in `contracts`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unread: Vec<ContractSummary>,
    pub unresolved: Vec<UnresolvedHit>,
    /// Source files over the size limit, not read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
}
