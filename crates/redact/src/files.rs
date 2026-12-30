//! Files that exist to hold secrets.

use regex::Regex;
use std::sync::OnceLock;

/// Endings that no pattern of [`is_secret_file`] has, apart from `.env.<anything>`.
#[rustfmt::skip]
const SOURCE: &[&str] = &[
    "java", "kt", "kts", "py", "ts", "tsx", "js", "jsx", "mts", "cts", "mjs", "cjs", "vue", "svelte", "go", "rs",
    "rb", "php", "cs", "swift", "scala", "dart", "c", "cc", "cpp", "h", "hpp", "sql", "sh", "log", "jsonl",
];

/// Is this a credential file by its name: `.env`, `id_rsa`, `*.pem`, `credentials.json`?
/// Templates such as `.env.example` are not.
pub fn is_secret_file(path: &str) -> bool {
    // Most files are no candidates: answer without building the patterns
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let env = name
        .get(..5)
        .is_some_and(|n| n.eq_ignore_ascii_case(".env."));
    let end = name.rsplit_once('.').map_or("", |(_, e)| e);
    if !env && SOURCE.iter().any(|s| end.eq_ignore_ascii_case(s)) {
        return false;
    }
    static RE: OnceLock<(Regex, Regex)> = OnceLock::new();
    let (secret, template) = RE.get_or_init(|| {
        (
            crate::re(
                r"(?x)(?:^|/)(?:
                    \.env(?:\.[\w.-]+)? | [\w.-]*\.env | \.envrc |
                    [\w.-]*\.(?:pem|key|p12|pfx|jks|keystore|ppk|kdbx|asc|gpg|tfvars|tfstate|ovpn|mobileprovision) |
                    [\w.-]*\.tfvars\.json | [\w.-]*\.tfstate\.backup |
                    id_(?:rsa|dsa|ecdsa|ed25519)(?:_\w+)? |
                    \.netrc | _netrc | \.pgpass | \.npmrc | \.pypirc | \.git-credentials | \.htpasswd | \.my\.cnf |
                    \.vault-token | shadow | gshadow | master\.key | credentials | kubeconfig(?:\.ya?ml)? |
                    \.kube/config | \.docker/config\.json | \.dockercfg | \.dockerconfigjson |
                    (?:[\w.-]*[._-])?(?:secrets?|credentials?|creds)(?:[._-][\w.-]*)?\.(?:json|ya?ml|toml|properties|ini|txt|cfg|conf|xml) |
                    service[_-]?account[\w.-]*\.json | client_secret[\w.-]*\.json
                )$",
            ),
            crate::re(r"(?:^|[._-])(?:example|sample|template|tmpl|dist|defaults?|schema)(?:[._-]|$)"),
        )
    });
    let path = path.replace('\\', "/").to_ascii_lowercase();
    let name = path.rsplit('/').next().unwrap_or(&path);
    secret.is_match(&path) && !template.is_match(name) && !name.ends_with(".pub")
}

/// [`is_secret_file`], or a manifest with a Kubernetes `Secret` in it.
pub fn is_secret_source(path: &str, content: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let manifest = [".yaml", ".yml", ".json"]
        .iter()
        .any(|e| lower.ends_with(e));
    is_secret_file(path) || (manifest && is_secret_manifest(content))
}

pub(crate) fn is_secret_manifest(content: &str) -> bool {
    static KIND: OnceLock<Regex> = OnceLock::new();
    KIND.get_or_init(|| {
        crate::re(
            r#"(?m)(?:^\s*(?:-\s+)?|[{,]\s*)\\*["']?kind\\*["']?\s*:\s*\\*["']?Secret\\*["']?\s*(?:[,}]|#.*$|$)"#,
        )
    })
    .is_match(content)
}

/// A value in a secret store that is plainly a setting: a port, a flag, a word, an address.
pub fn is_plain_value(value: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        crate::re(
            r"(?x)^(?:
                | \d{1,5} | (?i:true|false|yes|no|on|off|null|none) |
                [a-z][a-z]{0,15}(?:[._/-](?:[a-z]{1,15}|v?\d{1,3})){0,5}(?::\d{2,5})? |
                [A-Z][a-z]{1,15} | \d{1,3}(?:\.\d{1,3}){3}(?::\d+)? |
                [a-z][a-z0-9+.-]*://[^@?\#]* | /[\w./-]* | \$\{[^}]*\} | \$\w+ | \{\{.*\}\} | [|>][+-]?
            )$",
        )
    });
    let v = value.trim().trim_matches(['"', '\'']);
    let v = v.split(" #").next().unwrap_or(v).trim();
    re.is_match(v)
}
