//! Which names hold a secret, and which values after such a name do not.

use regex::Regex;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;

/// A word that makes a name secret wherever it stands.
const SECRET_WORDS: &[&str] = &[
    "password",
    "passwords",
    "passwd",
    "pwd",
    "pass",
    "passphrase",
    "passcode",
    "secret",
    "secrets",
    "token",
    "tokens",
    "credential",
    "credentials",
    "creds",
    "cred",
    "authorization",
    "cookie",
    "cookies",
    "jwt",
    "otp",
    "totp",
    "cvv",
    "cvc",
    "cvv2",
    "ssn",
    "apikey",
    "pincode",
    "jsessionid",
    "phpsessid",
    "sessid",
    "requirepass",
    "masterauth",
    "pw",
    "pswd",
    "psw",
    "passwrd",
    "pword",
    "psk",
    "pepper",
    "tkn",
    "authtok",
    "sessionid",
    "bindpw",
    "dbpw",
    "rootpw",
    "userpw",
    "senha",
    "contrasena",
    "clave",
    "passe",
    "contraseña",
    "motdepasse",
    "mdp",
    "passwort",
    "kennwort",
    "密码",
    "密碼",
    "パスワード",
];

/// Names that also hold other things: they count only with a value that looks like a credential.
const VAGUE: &[&str] = &[
    "auth",
    "authentication",
    "basicauth",
    "userpwd",
    "bearer",
    "sid",
];

/// `<word> key`: `api_key` is a secret, `primary_key` is not.
const KEY_KINDS: &[&str] = &[
    "api",
    "secret",
    "private",
    "priv",
    "access",
    "encryption",
    "encrypt",
    "decryption",
    "encrypted",
    "signing",
    "sign",
    "signature",
    "session",
    "master",
    "auth",
    "account",
    "shared",
    "storage",
    "hmac",
    "aes",
    "rsa",
    "ssh",
    "ssl",
    "tls",
    "pgp",
    "gpg",
    "jwt",
    "admin",
    "app",
    "application",
    "deploy",
    "consumer",
    "subscription",
    "license",
    "service",
    "webhook",
    "client",
    "partner",
    "bot",
    "root",
    "cipher",
    "crypto",
    "crypt",
    "security",
    "host",
    "vault",
    "enc",
    "preshared",
    "unseal",
    "secure",
    "certificate",
    "fernet",
    "rapidapi",
    "functions",
    "integration",
    "merchant",
    "anon",
    "stripe",
    "openai",
    "anthropic",
    "gemini",
    "groq",
    "sendgrid",
    "mailgun",
    "twilio",
    "firebase",
    "fcm",
    "google",
    "maps",
    "aws",
    "azure",
    "gcp",
    "s3",
    "github",
    "gitlab",
    "slack",
    "datadog",
    "sentry",
    "algolia",
    "fastly",
];

/// Of these a dotted `<word>.key` is mostly the key of an entry: `client.key`, `event.app.key`.
const NOT_WITH_A_DOT: &[&str] = &[
    "app",
    "application",
    "account",
    "client",
    "service",
    "admin",
    "host",
    "root",
    "bot",
    "partner",
    "consumer",
    "session",
    "storage",
    "shared",
    "access",
    "subscription",
    "functions",
    "maps",
    "google",
];

/// Two-word names that hold a secret.
const PAIRS: &[(&str, &str)] = &[
    ("pin", "code"),
    ("card", "number"),
    ("card", "no"),
    ("national", "id"),
    ("citizen", "id"),
    ("id", "card"),
    ("signed", "cookie"),
    ("connect", "sid"),
    ("identified", "by"),
    ("pass", "word"),
    ("verification", "code"),
    ("confirmation", "code"),
    ("activation", "code"),
    ("security", "code"),
    ("recovery", "code"),
    ("recovery", "codes"),
    ("backup", "code"),
    ("backup", "codes"),
    ("unlock", "code"),
    ("login", "code"),
    ("auth", "code"),
    ("access", "code"),
    ("pairing", "code"),
    ("sms", "code"),
    ("mfa", "code"),
    ("2fa", "code"),
    ("time", "code"),
    ("code", "verifier"),
    ("client", "assertion"),
    ("saml", "response"),
    ("saml", "assertion"),
    ("security", "answer"),
    ("seed", "phrase"),
    ("recovery", "phrase"),
    ("shared", "signature"),
    ("access", "signature"),
    ("cookie", "header"),
    ("auth", "header"),
    ("authorization", "header"),
    ("auth", "info"),
];

/// Endings glued to other words: `PGPASSWORD`, `authtoken`, `privatekey`.
const GLUED: &[&str] = &[
    "password",
    "passwd",
    "passphrase",
    "secret",
    "token",
    "apikey",
    "privatekey",
    "accesskey",
    "secretkey",
    "secretkeybase",
    "authkey",
    "signingkey",
    "encryptionkey",
    "sessionkey",
    "masterkey",
    "accountkey",
    "credentials",
    "cardnumber",
    "dbpass",
    "userpass",
    "smtppass",
    "pwd",
    "storepass",
    "keypass",
    "adminpass",
    "adminpw",
    "smtppw",
    "appkey",
    "apikeys",
    "clientkey",
    "licensekey",
    "sharedkey",
    "passwordhash",
    "passwordplain",
];

/// A last word that says the name is *about* a secret: `token_url`, `password_length`.
const ABOUT: &[&str] = &[
    "enum",
    "state",
    "lifecycle",
    "coverage",
    "url",
    "urls",
    "uri",
    "uris",
    "endpoint",
    "endpoints",
    "path",
    "paths",
    "file",
    "files",
    "filename",
    "dir",
    "directory",
    "folder",
    "location",
    "name",
    "names",
    "type",
    "types",
    "kind",
    "prefix",
    "suffix",
    "length",
    "len",
    "size",
    "count",
    "counts",
    "counter",
    "limit",
    "limits",
    "max",
    "min",
    "ttl",
    "expiry",
    "expires",
    "expired",
    "expire",
    "expiration",
    "at",
    "in",
    "on",
    "age",
    "lifetime",
    "duration",
    "timeout",
    "seconds",
    "minutes",
    "hours",
    "days",
    "ms",
    "enabled",
    "enable",
    "disabled",
    "required",
    "optional",
    "valid",
    "invalid",
    "missing",
    "present",
    "exists",
    "found",
    "policy",
    "rule",
    "rules",
    "version",
    "ref",
    "refs",
    "reference",
    "provider",
    "providers",
    "store",
    "manager",
    "service",
    "class",
    "format",
    "algorithm",
    "alg",
    "field",
    "fields",
    "column",
    "table",
    "index",
    "label",
    "placeholder",
    "hint",
    "help",
    "usage",
    "used",
    "remaining",
    "total",
    "price",
    "cost",
    "budget",
    "error",
    "errors",
    "message",
    "status",
    "state",
    "reset",
    "form",
    "page",
    "screen",
    "view",
    "input",
    "button",
    "change",
    "changed",
    "updated",
    "rotation",
    "interval",
    "pattern",
    "regex",
    "strength",
    "score",
    "position",
    "source",
    "scope",
    "scopes",
    "issuer",
    "audience",
    "owner",
    "user",
    "username",
    "email",
    "title",
    "description",
    "topic",
    "queue",
    "event",
    "events",
    "route",
    "channel",
    "bucket",
    "group",
    "groups",
    "role",
    "mode",
    "id",
    "ids",
    "encoder",
    "decoder",
    "validator",
    "verifier",
    "generator",
    "factory",
    "filter",
    "handler",
    "interceptor",
    "repository",
    "controller",
    "exception",
    "request",
    "response",
    "dto",
    "entity",
    "config",
    "configuration",
    "settings",
    "options",
    "props",
    "util",
    "utils",
    "helper",
    "test",
    "tests",
    "spec",
    "module",
    "component",
    "samesite",
    "domain",
    "secure",
    "httponly",
    "requests",
    "per",
    "rate",
    "mount",
    "mounts",
    "volume",
    "header",
    "headers",
    "accessor",
    "exp",
    "iat",
    "function",
    "fn",
    "callback",
    "until",
    "retries",
    "retry",
    "attempts",
    "attempt",
    "failures",
];

/// First words of a function that looks a secret up: its argument is a name, not the secret.
const LOOKUPS: &[&str] = &[
    "get",
    "find",
    "load",
    "read",
    "fetch",
    "has",
    "is",
    "check",
    "validate",
    "verify",
    "delete",
    "remove",
    "create",
    "generate",
    "parse",
    "revoke",
    "refresh",
    "count",
    "list",
    "show",
    "gen",
    "decode",
    "split",
    "compare",
    "extract",
    "require",
    "invalidate",
    "expire",
];

/// `clientSecret`, `CLIENT_SECRET`, `client-secret` → client, secret
fn words(name: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut word = String::new();
    let chars: Vec<char> = name.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if !c.is_alphanumeric() {
            if !word.is_empty() {
                out.push(std::mem::take(&mut word));
            }
            continue;
        }
        let starts = c.is_uppercase()
            && i > 0
            && (chars[i - 1].is_lowercase()
                || chars[i - 1].is_ascii_digit()
                || (chars[i - 1].is_uppercase()
                    && chars.get(i + 1).is_some_and(|n| n.is_lowercase())));
        if starts && !word.is_empty() {
            out.push(std::mem::take(&mut word));
        }
        word.extend(c.to_lowercase());
    }
    if !word.is_empty() {
        out.push(word);
    }
    out
}

fn names_secret(words: &[String]) -> bool {
    words.iter().enumerate().any(|(i, w)| {
        let w = w.trim_end_matches(|c: char| c.is_ascii_digit());
        let after = |list: &[&str]| i > 0 && list.contains(&words[i - 1].as_str());
        SECRET_WORDS.contains(&w)
            || GLUED.iter().any(|g| w.ends_with(g))
            || w == "salt"
            || i + 1 == words.len() && (matches!(w, "pin" | "mnemonic") || VAGUE.contains(&w))
            || (matches!(w, "key" | "keys") && after(KEY_KINDS))
            || PAIRS
                .iter()
                .any(|(a, b)| w == *b && i > 0 && words[i - 1] == *a)
    })
}

/// Does a field, setting or variable of this name hold a secret?
pub fn is_secret_key(name: &str) -> bool {
    thread_local! {
        // The same few field names come back in every record of a log
        static KNOWN: RefCell<HashMap<String, bool>> = RefCell::new(HashMap::new());
    }
    if name.len() > 200 {
        return false;
    }
    KNOWN.with(|known| {
        if let Some(&secret) = known.borrow().get(name) {
            return secret;
        }
        let secret = decide(name);
        let mut known = known.borrow_mut();
        if known.len() < 10_000 {
            known.insert(name.to_string(), secret);
        }
        secret
    })
}

fn decide(name: &str) -> bool {
    // An `.npmrc` and a header, whose names say too little by their words
    if ["_auth", "x-auth", "x_auth"].contains(&name.to_ascii_lowercase().as_str()) {
        return true;
    }
    if name.contains("รหัสผ่าน") || name.ends_with("sonar.login") {
        return true;
    }
    if is_auth_header(name) {
        return true;
    }
    let constant = name.rsplit('.').next().unwrap_or(name);
    let constant = constant.bytes().all(|b| !b.is_ascii_lowercase());
    let name = name
        .strip_suffix("_CONFIG")
        .filter(|_| constant)
        .unwrap_or(name);
    let path = segments(name);
    let Some((leaf, parents)) = path.split_last() else {
        return false;
    };
    let last = leaf[leaf.len() - 1].as_str();
    // Vault's `secret_id` is a credential; every other `…_id` is a name
    if leaf.ends_with(&["secret".to_string(), "id".to_string()]) {
        return true;
    }
    let pair = |(a, b): &(&str, &str)| last == *b && leaf.len() > 1 && leaf[leaf.len() - 2] == *a;
    let paired = PAIRS.iter().any(pair) || leaf.ends_with(&["role".into(), "key".into()]);
    if leaf.len() > 1 && !paired && ABOUT.contains(&last) {
        return false;
    }
    if paired || names_secret(leaf) {
        return true;
    }
    let Some(parent) = parents.last() else {
        return false;
    };
    // `jwt.key`, `stripe.key`; `secret.value`, but not a parser's `token.value`
    let of = parent[parent.len() - 1].as_str();
    if leaf.len() == 1 && matches!(last, "key" | "keys") && !is_collection(parent) {
        return KEY_KINDS.contains(&of) && !NOT_WITH_A_DOT.contains(&of) || of.ends_with("token");
    }
    if leaf.len() == 1 && matches!(last, "value" | "val" | "default" | "example") {
        return names_secret(parent) && !matches!(of, "token" | "tokens" | "pin");
    }
    // `basic.auth.user.info`, `basicauth.users`
    if matches!(last, "users" | "info") && name.to_ascii_lowercase().contains("auth.") {
        return true;
    }
    // `secrets.stripe`, `api-keys.acme`
    !ABOUT.contains(&last) && parents.iter().any(|p| is_collection(p))
}

/// `X-Session-Id`, `X-Hub-Signature`, `X-Acme-Key`: a header for one request says more by such a
/// name than a field does.
fn is_auth_header(name: &str) -> bool {
    if name.eq_ignore_ascii_case("dpop") {
        return true;
    }
    if !name.contains('-') || name.starts_with('-') {
        return false;
    }
    let name = name.to_ascii_lowercase();
    let known = [
        "request",
        "idempotency",
        "cache",
        "routing",
        "partition",
        "message",
        "object",
    ];
    name.ends_with("session-id")
        || matches!(name.as_str(), "x-session" | "x-hub-signature-256")
        || name.ends_with("-signature")
        || name
            .strip_prefix("x-")
            .and_then(|n| n.strip_suffix("-key"))
            .is_some_and(|n| !known.iter().any(|k| n.contains(k)))
}

/// `Jwt:Key`, `jwt.key`, `jwt/key`: the words of each part.
fn segments(name: &str) -> Vec<Vec<String>> {
    let parts = name.split(['.', '/', ':']).map(words);
    parts.filter(|w| !w.is_empty()).collect()
}

/// Several secrets, each under a name of its own: `api_keys`, `passwords`.
fn is_collection(words: &[String]) -> bool {
    words.last().is_some_and(|w| {
        matches!(
            w.as_str(),
            "secrets" | "credentials" | "creds" | "passwords" | "tokens" | "apikeys"
        )
    }) || words.ends_with(&["api".to_string(), "keys".to_string()])
}

/// The same for a whole name: may the members of such a map be secrets?
pub(crate) fn holds_many(name: &str) -> bool {
    segments(name).last().is_some_and(|w| is_collection(w))
}

/// `expires_in`, `type`, `scope`: a name that speaks about a secret.
pub(crate) fn is_about(name: &str) -> bool {
    let words = words(name);
    words.last().is_some_and(|w| ABOUT.contains(&w.as_str()))
}

/// The field that names another one: `{"name": "DB_PASSWORD", "value": "x"}`.
pub fn is_name_field(field: &str) -> bool {
    matches!(
        field.to_ascii_lowercase().as_str(),
        "name"
            | "key"
            | "k"
            | "header"
            | "field"
            | "path"
            | "param"
            | "parameter"
            | "property"
            | "attribute"
            | "variable"
            | "setting"
            | "propertyname"
            | "parameterkey"
            | "id"
            | "loc"
    )
}

/// The field that holds the value of the one that is named beside it.
pub fn is_value_field(field: &str) -> bool {
    matches!(
        field.to_ascii_lowercase().replace('_', "").as_str(),
        "value"
            | "values"
            | "val"
            | "v"
            | "default"
            | "defaultvalue"
            | "input"
            | "example"
            | "rejectedvalue"
            | "attemptedvalue"
            | "old"
            | "new"
            | "oldvalue"
            | "newvalue"
            | "parametervalue"
            | "propertyvalue"
            | "stringvalue"
    )
}

/// May a call of this name take the secret as its argument: `setPassword("x")`, `Password("x")`?
pub(crate) fn is_setter(name: &str) -> bool {
    let leaf = name.rsplit('.').next().unwrap_or(name);
    !words(leaf).iter().any(|w| LOOKUPS.contains(&w.as_str()))
}

/// `max_tokens`, `TOKEN_IDENT`, `keys`: names that often hold a number that is no secret.
pub(crate) fn counts(name: &str) -> bool {
    let path = segments(name);
    let countable = ["token", "tokens", "key", "keys"];
    let last = path.iter().rev().take(2).flatten();
    last.into_iter().any(|w| countable.contains(&w.as_str())) || path == [["pass"]]
}

/// A number under a name such as `pan` or `card.number` that a payment card could have.
pub fn is_card_field(name: &str, number: &str) -> bool {
    let words = words(name);
    let digits = number.bytes().filter(u8::is_ascii_digit).count();
    words.iter().any(|w| w == "pan" || w.ends_with("card"))
        && (13..=19).contains(&digits)
        && number
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b' ' | b'-'))
        && is_payment_like(number)
}

/// A value that a secret name can have without giving anything away: a reference, a placeholder, a
/// flag, a count.
///
/// `explicit` says that the text assigns the value; after `invalid token: ` a word can be prose.
pub(crate) fn value_is_harmless(key: &str, value: &str, explicit: bool) -> bool {
    static RE: OnceLock<(Regex, Regex, Regex)> = OnceLock::new();
    let (reference, path, count) = RE.get_or_init(|| {
        (
            crate::re(
                r#"(?ix)^(?:
                    \$\{[^}:]*(?::\?[^}]*)?\} | \$\{\{.*\}\} | \$\([^)]*\) | (?-i:\$[A-Z0-9_]+ | \$[A-Za-z_]+\d?) | %\w+% |
                    \#\{.*\} | <[^>\d]*\d?> | <\w*\s[^>]*> | \*+ | x{3,} | \.\.\. | … |
                    %[a-z@] | \{[\w.:!]*\} | \$\{ | (?-i::[a-z_]\w*) | \?\d* |
                    (?:process\.env|import\.meta\.env|os\.environ|env|secrets|vars|var|local|data|config|settings|self|this)[.\[(][^+]* |
                    (?:std::)?(?:env::var|getenv|os\.getenv|System\.getenv)\(.*\) |
                    null | nil | none | undefined | read | write | true | false | yes | no | nan |
                    redacted | \[redacted\] | \[filtered\] | masked | hidden | empty | missing | required | \[object.* |
                    (?:expired|invalid|valid|denied|revoked|rejected|refused|failed|mismatch|absent|unknown|unset|ok)[.,!]? |
                    \#\d+ | --[a-z][a-z\-]* | -[a-z]{1,2} | utf-\d+ | stable | experimental | unsupported | function |
                    [\^~>=<v]*\d+(?:\.\d+){2,}(?:-[\w.\-]+)? | \^\d+(?:\.\d+)* | 0\.\d+ | \\+w[+*] |
                    &(?:'\w+\s+)?(?:mut\s+)?(?:\[?[iu]\d+\b.* | str | string | \w*key) |
                    str | string | text | int | integer | number | bool | boolean |
                    [|>][+-]?
                )$"#,
            ),
            // `/oauth/token`, `https://id.example.com/token`: random text has capitals or digits
            crate::re(r"^(?:https?:/|\.{0,2})/[a-z][a-z_{}:.\-$]*(?:/[a-z0-9_{}:.\-$]*)*$"),
            crate::re(r"^(?:-?\d{1,9}(?:\.\d+)?[a-z%]{0,3}|\d{1,3}(?:,\d{3})+|\d{1,9}/\d{1,9}|[a-z_]+=\d{1,9})$"),
        )
    });
    let v = value.trim();
    // Masked before; but of `<redacted>:x1y2z3` a part is left
    let masked = v.contains(crate::MASK)
        && !v
            .replace(crate::MASK, "")
            .bytes()
            .any(|b| b.is_ascii_digit());
    if v.is_empty() || masked || reference.is_match(v) || path.is_match(v) {
        return true;
    }
    // password: "DB_PASSWORD" says where the password is
    let env = |b: u8| b.is_ascii_uppercase() || b == b'_';
    if v.contains('_') && v.bytes().all(env) && is_secret_key(v) {
        return true;
    }
    // `"forget-password": "forget-password"`, an enum
    if v == key && words(v).len() > 1 {
        return true;
    }
    // `(`, `,`: a token of a parser
    if v.len() <= 3 && !v.bytes().any(|b| b.is_ascii_alphanumeric()) && v.is_ascii() {
        return true;
    }
    // `{{ vault_password }}`, but not `{{ password | default("x") }}`
    if v.starts_with("{{") && v.ends_with("}}") {
        static LITERAL: OnceLock<Regex> = OnceLock::new();
        let quoted = r#"(\w*\(\s*)?["']([^"']+)["']"#;
        let literal = LITERAL.get_or_init(|| crate::re(quoted));
        let gives = |c: regex::Captures| {
            let call = c
                .get(1)
                .map_or("", |m| m.as_str().trim_end_matches(['(', ' ']));
            matches!(call, "" | "default" | "d") && !is_secret_key(&c[2]) && c[2] != *"/"
        };
        return !literal.captures_iter(v).any(gives);
    }
    let leaf = segments(key).pop().unwrap_or_default();
    let is = |word: &str| leaf.last().is_some_and(|w| w == word);
    if is("pin") {
        return !(4..=8).contains(&v.len()) || !v.bytes().all(|b| b.is_ascii_digit());
    }
    if is("mnemonic") || is("phrase") && !leaf.iter().any(|w| w == "pass") {
        return v.split_whitespace().count() < 6;
    }
    // authHeader = "Authorization"
    if is("header") && v.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-') {
        return true;
    }
    let vague = leaf.last().is_some_and(|w| VAGUE.contains(&w.as_str()));
    if vague && !key.contains('-') && !key.starts_with('_') && !is_login(v, is("auth")) {
        return true;
    }
    let has = |list: &[&str]| leaf.iter().any(|w| list.contains(&w.as_str()));
    // `tokens: 512`, `pass: 12 fail: 0`; one token can be a number too, but not such a small one
    let tokens = |p: &Vec<String>| p.iter().any(|w| w == "tokens");
    let many = segments(key).iter().rev().take(2).any(tokens) || (has(&["keys"]) && v.len() <= 6);
    if counts(key) && count.is_match(v) && (many || v.len() <= 5) {
        return true;
    }
    if leaf.last().is_some_and(|w| w.ends_with("pwd")) && v.starts_with(['/', '~']) {
        return true;
    }
    // "invalid token: expired", "Authorization: denied": a word of the sentence
    let word = v.trim_end_matches(['.', ',', '!', '?', ';', ':']);
    // "password: too short"
    const SENTENCE: &[&str] = &[
        "too",
        "must",
        "should",
        "cannot",
        "is",
        "was",
        "not",
        "may",
        "needs",
        "validation",
        "minimum",
        "maximum",
        "at",
        "only",
        "does",
        "has",
        "contains",
        "wrong",
        "incorrect",
    ];
    if !explicit && SENTENCE.contains(&word) {
        return true;
    }
    // A parser's `token=EOF`
    if leaf.last().is_some_and(|w| w == "token")
        && v.len() <= 12
        && v.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')
    {
        return true;
    }
    !explicit
        && word.len() < 16
        && word.bytes().all(|b| b.is_ascii_alphabetic())
        && (counts(key) || has(&["jwt", "authorization", "cookie", "cookies"]))
}

/// `user:x`, `neo4j/x` or a long token, as the value of a name like `auth`.
fn is_login(v: &str, plain: bool) -> bool {
    if v.contains("//") || v.contains(char::is_whitespace) {
        return false;
    }
    let (mut digit, mut upper, mut lower) = (false, false, false);
    for b in v.bytes() {
        digit |= b.is_ascii_digit();
        upper |= b.is_ascii_uppercase();
        lower |= b.is_ascii_lowercase();
    }
    let Some((user, rest)) = v.split_once([':', '/']) else {
        return odd_word(v)
            || v.len() >= 12 && (digit || v.ends_with('=')) && lower && (upper || v.len() >= 24);
    };
    let port = rest.len() <= 5 && rest.bytes().all(|b| b.is_ascii_digit());
    let telling = |b: u8| b.is_ascii_digit() || b.is_ascii_uppercase();
    let telling = rest.bytes().any(telling) || odd_word(rest);
    !user.is_empty() && rest.len() >= 4 && !port && !rest.contains('/') && (telling || !plain)
}

/// A run of small letters that is too long for most words and has no usual ending.
pub(crate) fn odd_word(v: &str) -> bool {
    let endings = [
        "tion", "tions", "ment", "ments", "ing", "able", "ible", "ized", "ised", "trator",
    ];
    let endings = [
        &endings[..],
        &["ality", "ility", "ness", "ally", "ured", "ated"],
    ]
    .concat();
    (14..=64).contains(&v.len())
        && v.bytes().all(|b| b.is_ascii_lowercase())
        && !endings.iter().any(|e| v.ends_with(e))
}

/// Random enough to be a secret when a secret name stands somewhere before it: no word, no
/// algorithm, no path, no hash.
pub(crate) fn looks_random(v: &str) -> bool {
    if !(8..=300).contains(&v.len())
        || v.contains(|c: char| c.is_whitespace() || "{}<>()".contains(c))
    {
        return false;
    }
    let (mut digits, mut upper, mut lower) = (0, 0, 0);
    for b in v.bytes() {
        digits += usize::from(b.is_ascii_digit());
        upper += usize::from(b.is_ascii_uppercase());
        lower += usize::from(b.is_ascii_lowercase());
    }
    let known = [
        "sha", "aes", "hmac", "pbkdf", "rsa", "utf", "md5", "base64", "pkcs", "x509", "oauth",
        "iso",
    ];
    let names = |v: &str| {
        let v = v.to_ascii_lowercase();
        v.len() < 24 && known.iter().any(|k| v.contains(k))
    };
    let path = v.contains("//") || v.starts_with(['/', '.', '~', '#', '@']) || v.contains("./");
    // `com.example.OrderV2`, `orders.v1`
    let dotted = v.contains('.') && v.split('.').all(|p| p.len() < 16) && !v.contains(['!', '$']);
    let letters = v.bytes().all(|b| b.is_ascii_alphanumeric());
    let mixed = digits > 0 && upper > 0 && lower > 0;
    (mixed || (digits >= 3 && lower >= 3 && letters && v.bytes().any(|b| b > b'f')))
        && !path
        && !dotted
        && !names(v)
}

/// A card number with the right check digit.
pub(crate) fn is_payment_like(number: &str) -> bool {
    let digits = number.bytes().filter(u8::is_ascii_digit).rev();
    let sum: u32 = digits
        .enumerate()
        .map(|(i, b)| {
            let d = u32::from(b - b'0');
            match i % 2 {
                1 if d > 4 => d * 2 - 9,
                1 => d * 2,
                _ => d,
            }
        })
        .sum();
    sum % 10 == 0
}
