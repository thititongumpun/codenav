//! Values that are recognisable without a name: URLs with a password, options of programs, calls
//! that take a secret at a fixed place.

use crate::keys::{is_payment_like, odd_word, value_is_harmless};
use crate::{files, has_digit, is_key_material, is_secret_key, learn, re, sql, MASK};
use aho_corasick::{AhoCorasick, AhoCorasickKind};
use regex::{Captures, Regex};
use std::borrow::Cow;
use std::sync::OnceLock;

#[derive(Clone, Copy, PartialEq)]
enum Keep {
    /// Mask the whole match
    Nothing,
    /// Keep group 1, mask the rest
    Lead,
    /// Keep group 1 and group 3, mask group 2
    Around,
    /// Like `Around`, if group 2 looks random rather than like a word
    Random,
    /// The password of `auth = ("user", "x")`, but not the second of a list of names
    Login,
    /// An option of a program: `docker login -p x`
    Option,
    /// A value whose name comes after it, in group 3
    Named,
    /// The data of a Kubernetes `Secret` in one line of JSON
    Store,
    /// A long base64 literal in quotes: a key or a certificate
    Blob,
    /// A card number, if its check digit is right
    Card,
}

/// A value that is recognisable without a name. The pattern is built when a text first holds one
/// of the `needs`: these tools run for a few milliseconds, and most texts need none of them.
pub(crate) struct Shape {
    needs: &'static [&'static str],
    pattern: &'static str,
    keep: Keep,
    re: OnceLock<Regex>,
}

const fn shape(needs: &'static [&'static str], pattern: &'static str, keep: Keep) -> Shape {
    Shape {
        needs,
        pattern,
        keep,
        re: OnceLock::new(),
    }
}

const COUNT: usize = 53;

pub(crate) static SHAPES: [Shape; COUNT] = [
    shape(
        &["PRIVATE KEY"],
        r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY[A-Z ]*-----[\s\S]*?(?:-----END [A-Z0-9 ]*PRIVATE KEY[A-Z ]*-----|$)",
        Keep::Nothing,
    ),
    // https://token:x-oauth-basic@host
    shape(
        &["x-oauth-basic@"],
        r#"(https?://)([^\s/:@"'<>]+)(:x-oauth-basic@)"#,
        Keep::Around,
    ),
    // scheme://user:password@host, "://user:password@" + host, "//user:password@" + host
    shape(
        &["://", "\"//", "'//", "`//", "}//"],
        r#"((?:(?:[A-Za-z][A-Za-z0-9+.\-]*)?:|["'`}])//[^\s/:@"'<>?#]*:)([^\s/"'<>?#]+)(@)"#,
        Keep::Around,
    ),
    // The same with a `/` in the password; http is out, `http://host:80/a@b` is a path
    shape(
        &["://"],
        r#"((?:^|[^\w+.\-])[a-gi-z][a-z0-9+.\-]*://[^\s/:@"'<>?#]*:)([^\s"'<>@]+)(@)"#,
        Keep::Around,
    ),
    // https://token@host
    shape(
        &["://"],
        r#"((?:https?|trojan|vless|ss|amqps?|rediss?)://)([^\s/:@"'<>?#]{16,})(@)"#,
        Keep::Around,
    ),
    // smtps://bob@example.test:password@host, https://token:@host
    shape(
        &["://"],
        r#"([A-Za-z][A-Za-z0-9+.\-]*://[^\s/:@"'<>?#]+@[\w.\-]+:)([^\s/"'<>?#]+)(@)"#,
        Keep::Around,
    ),
    shape(
        &["://"],
        r#"(https?://)([^\s/:@"'<>?#]{8,})(:@)"#,
        Keep::Around,
    ),
    // user:password@host:5432, user:password@/db
    shape(
        &["@"],
        r#"((?:^|[\s"'`=(])(?://)?[A-Za-z][\w.\-]*:)([^\s"'`@:/<>]+)(@(?:/|\(|[\w.\-]+(?::\d{2,5}\b|:?/)))"#,
        Keep::Random,
    ),
    // user:password@tcp(host), jdbc:oracle:thin:user/password@host
    shape(
        &["@tcp(", "@unix("],
        r#"((?:^|[\s"'`=])[\w.\-]+:)([^\s"'`]+)(@(?:tcp|unix)\()"#,
        Keep::Around,
    ),
    shape(
        &["jdbc:oracle:"],
        r#"(jdbc:oracle:\w+:[^\s/@:"']+/"?)([^\s@"']+)("?@)"#,
        Keep::Around,
    ),
    // curl -u user:password
    shape(
        &["-u"],
        r#"((?:^|[\s"'\[,])(?:-u|--user|--proxy-user)(?:\s+|=|["']\s*,\s*|)["'][^\s:"']+:)([^"']+)()"#,
        Keep::Option,
    ),
    shape(
        &["-u"],
        r#"((?:^|[\s"'])(?:-u|--user|--proxy-user)(?:\s+|=)[^\s:"']+:["']?)([^\s"']+)()"#,
        Keep::Option,
    ),
    shape(
        &["curl"],
        r#"(\bcurl\b[^\n|;]*?\s-[A-Za-z]*u\s*["']?[^\s:"'\-][^\s:"']*:["']?)([^\s"']+)()"#,
        Keep::Option,
    ),
    // One command with a user and a password: mongosh -u app -p x, ["mysql", "-uroot", "-px"]
    shape(
        &["-p", "-P", "-w"],
        r#"((?:^|[\s"',])(?:-u|-U|--user(?:name)?|-user)[\s"',=]*[^\s"',=][^\s"',]*[^\n|;&]*?[\s"',](?:-p|-P|-w|--pass[\s"',=])[\s"',=]*?["'])([^"',\[\]][^"']*)()"#,
        Keep::Option,
    ),
    shape(
        &["-p", "-P", "-w"],
        r#"((?:^|[\s"',])(?:-u|-U|--user(?:name)?|-user)[\s"',=]*[^\s"',=][^\s"',]*[^\n|;&]*?[\s"',](?:-p|-P|-w|--pass[\s"',=])[\s"',=]*)([^\s"',]+)()"#,
        Keep::Option,
    ),
    shape(
        &[
            "login",
            "sshpass",
            "redis-cli",
            "mysql",
            "mariadb",
            "curl",
            "mongo",
            "sqlcmd",
            "ldap",
            "zip",
            "7z",
            "rar ",
            "openssl",
            "ssh-keygen",
            "plink",
            "pscp",
            "altool",
            "keychain",
            "cqlsh",
            "cypher-shell",
        ],
        r#"(\b(?:(?:[\w\-]+\b[^\n|;&]*?\s)?login\s(?:[^\n|;&]*?\s)?(?:-p|--password)(?:\s+|=)|sshpass["',]*\s*["']?-p["']?,?\s*|redis-cli\b[^\n|;&]*?[\s"'](?:-a|--pass)["']?,?\s+|(?:mysql|mariadb)\w*\b[^\n|;&]*?[\s"']-p|curl\b[^\n]*?\s(?:-b|--cookie)\s+|mongo\w*\b[^\n|;&]*?\s-p\s*|sqlcmd\b[^\n|;&]*?\s-P\s*|(?:cqlsh|cypher-shell)\b[^\n|;&]*?\s-p\s*|ldap\w+\s[^\n|;&]*?\s-w\s+|(?:un)?zip\s[^\n|;&]*?-P\s*|(?:7z\w?|unrar|rar)\s[^\n|;&]*?\s-p|openssl\b[^\n|;&]*?\s(?:-[kK]\s+|-pass\w*\s+pass:)|ssh-keygen\b[^\n|;&]*?\s-N\s*|(?:plink|pscp)\b[^\n|;&]*?\s-pw\s+|altool\b[^\n|;&]*?\s-p\s+|unlock-keychain\s+-p\s+)["']?)([^\s"']+)()"#,
        Keep::Option,
    ),
    // vault login x, rabbitmqctl add_user bob x
    shape(
        &[
            "vault",
            "ngrok",
            "rabbitmqctl",
            "htpasswd",
            "mc ",
            "aws ",
            "net user",
            "sqlplus",
            "cargo login",
            "impdp",
            "expdp",
            "--from-literal",
            "gh secret",
        ],
        r#"(\b(?:vault\s+(?:login|operator\s+unseal)\s+(?:-\S+\s+)*(?:token=)?|ngrok\s+(?:config\s+add-)?authtoken\s+|rabbitmqctl\s+(?:add_user|change_password|authenticate_user)\s+\S+\s+|htpasswd\s+-\w*b\w*\s+\S+\s+\S+\s+|mc\s+(?:alias\s+set|config\s+host\s+add)\s+\S+\s+\S+\s+\S+\s+|aws\s+configure\s+set\s+\S*(?:secret|token)\S*\s+|aws\s+(?:ssm\s+put-parameter|secretsmanager)\b[^\n|;&]*?\s--(?:value|secret-string)[\s=]+|net\s+user\s+[^\s/]+\s+|cargo\s+login\s+|(?:sqlplus|impdp|expdp)\s+(?:-\w+\s+)*[^\s/]+/|gh\s+secret\s+set\s[^\n|;&]*?(?:-b|--body)[\s=]+|kubectl\b[^\n]*?\ssecret\s[^\n]*?--from-literal[\s=]["']?[\w.\-]+=)["']?)([^\s"'@]+)()"#,
        Keep::Option,
    ),
    shape(
        &["--from-literal"],
        r#"(\ssecret\s[^\n]*--from-literal[\s=]["']?[\w.\-]+=["']?)([^\s"'<]+)()"#,
        Keep::Option,
    ),
    // echo x | docker login --password-stdin
    shape(
        &["echo ", "printf "],
        r#"(\b(?:echo|printf)\s+(?:-n\s+)?(?:["']?%s(?:\\n)?["']?\s+)?["']?(?:[\w.\-]+:)?)([^\s"'|]+)(["']?\s*\|[^\n]*?(?:-stdin|\bchpasswd|sudo\s+-S|\bpasswd|--with-token)\b)"#,
        Keep::Around,
    ),
    shape(
        &["?", "&", ";"],
        r#"(?i)([?&;](?:sig|signature|sign|ticket|appid|session|j?session_?id|phpsessid|sid|X-(?:Amz|Goog)-(?:Signature|Credential|Security-Token))=)([^\s&"'<>#;]{8,})()"#,
        Keep::Around,
    ),
    shape(
        &["?", "&"],
        r#"([?&;](?:key|auth|code|hmac)=)([^\s&"'<>#]{10,})()"#,
        Keep::Random,
    ),
    shape(
        &["earer", "EARER", "asic", "ASIC"],
        r"(?i)(\b(?:bearer,?|basic)\s+)([A-Za-z0-9._~+/=\-]{8,})()",
        Keep::Random,
    ),
    // auth=("user", "x"), new UsernamePasswordCredentials("user", "x")
    shape(
        &[
            "uth",
            "redential",
            "login(",
            "signIn",
            ".basic(",
            "ttpBasic",
            "UserInfo",
            "UserPassword",
        ],
        r#"(?i)((?:\w*auth\\*["']?\s*[=:]\s*|\w*basic_?auth\w*\s*|\w*credentials?\s*|\w*passwordauthentication\w*\s*|\w*digest_?auth\w*\s*|(?:\.|->)(?:auth|basic)|\blogin|\bsignin\w*|\bhttpbasic|\buserinfo|\buserpassword)[(\[]\s*(?:\\*"[^"\\]*\\*"|'[^']*'|[^,"'()\[\]]+)\s*,\s*(?:Some\(\s*)?[brf]?\\*["'`])([^"'`\\]+)()"#,
        Keep::Login,
    ),
    // DriverManager.getConnection(url, "sa", "x"), new PDO(dsn, "root", "x")
    shape(
        &[
            "getConnection(",
            "Sequelize(",
            "PDO",
            "mysql",
            "MySQLdb",
            "PlainAuth(",
        ],
        r#"((?:getConnection|Sequelize|PDO(?:->__construct)?|mysqli?(?:_connect|->\w+)?|mysql\.connect\w*|MySQLdb\.connect|PlainAuth)\(\s*(?:\\*"[^"\\]*\\*"|'[^']*'|[^,"'()\[\]]+)\s*,\s*(?:\\*"[^"\\]*\\*"|'[^']*'|[^,"'()\[\]]+)\s*,\s*["'`])([^"'`]+)()"#,
        Keep::Around,
    ),
    // bcrypt.hash("x"), new SecretKeySpec("x".getBytes()), token.SignedString([]byte("x"))
    shape(
        &[
            "earer",
            "crypt",
            "ncoder.encode",
            "Hash::",
            "password_",
            "hmacShaKeyFor",
            "KeySpec",
            "SignedString",
            "CookieStore",
            "SymmetricSecurityKey",
            "Fernet",
            "NewCipher",
            "AES",
            "_hash(",
        ],
        r#"(\b(?:bearer_auth|setBearerAuth|bearerAuth|bcrypt\.(?:hash|hashSync|hashpw|compare|compareSync)|BCrypt\.(?:hashpw|checkpw|HashPassword)|\w*[eE]ncoder\.encode|Hash::(?:make|check)|password_hash|password_verify|generate_password_hash|\w*hmacShaKeyFor|(?:Secret|PBE)KeySpec|SignedString|NewCookieStore|SymmetricSecurityKey|Fernet|NewCipher|AES\.new)\((?:[\w.\[\]:]*\()*\s*b?["'`])([^"'`]+)()"#,
        Keep::Around,
    ),
    // createCipheriv("aes-256-cbc", "x", iv), AES_ENCRYPT(name, 'x')
    shape(
        &[
            "Cipheriv(",
            "CryptoJS.",
            "ENCRYPT(",
            "DECRYPT(",
            "crypt(",
            "hmac.",
        ],
        r#"((?:create(?:C|Dec)ipheriv|CryptoJS\.\w+(?:\.\w+)?|AES_(?:EN|DE)CRYPT|pgp_sym_(?:en|de)crypt|hmac\.New)\(\s*(?:\\*"[^"\\]*\\*"|'[^']*'|[^,"'()\[\]]+)\s*,\s*(?:[\w.\[\]:]*\()*["'`])([^"'`]+)()"#,
        Keep::Around,
    ),
    // jwt.sign(payload, "x"), createHmac("sha256", "x")
    shape(
        &["jwt.", "JWT.", "webtoken.", "mac", "HMAC", "signWith"],
        r#"((?:(?:jwt|JWT|jsonwebtoken)\.(?:sign|encode|verify|decode)\(\s*(?:\{(?:[^{}]|\{[^{}]*\})*\}|[^,"'`(){}]+|"[^"]*")\s*,\s*(?:key\s*=\s*)?|createHmac\(\s*["'][\w\-]+["']\s*,|\.HMAC\d+\(|hmac\.new\(|signWith\([^,"']+,)\s*(?:[\w.\[\]:]*\()*b?["'`])([^"'`]+)()"#,
        Keep::Around,
    ),
    // btoa("user:x")
    shape(
        &["btoa(", "Buffer.from(", "b64encode(", "encodeToString("],
        r#"((?:btoa|Buffer\.from|b64encode|encodeToString)\(\s*b?["'`][^\s:"'`]+:)([^"'`]+)()"#,
        Keep::Around,
    ),
    // {"value": "x", "name": "DB_PASSWORD"}
    shape(
        &["alue"],
        r#"(\\*["']?\b(?i:\w*value|default)\\*["']?\s*[:=]\s*\\*["'])([^"'\\]+)(\\*["']\s*,?\s*\\*["']?(?i:\w*name|\w*key|field|path|param\w*|property)\\*["']?\s*[:=]\s*\\*["'][\w.\-]+)"#,
        Keep::Named,
    ),
    // UPDATE settings SET value = 'x' WHERE name = 'smtp_password', SELECT 'x' AS password
    shape(
        &[
            "alue",
            "ALUE",
            "yping",
            "ntry",
            "pars",
            " AS ",
            " as ",
            "String \"",
        ],
        r#"(?i)(\b(?:value\s*=\s*|duplicate entry\s+|value\s+|typing\s+|parse\s+|parsing\s+|from string\s+|select\s+)["'`])([^"'`]+)(["'`](?:\s+where\s+\w+\s*=|[^"'`\n]{0,40}?\s(?:for|into|in|chain:)\s+(?:the\s+)?(?:(?:property|parameter|key|field|configuration|variable|env|var)\s+)*|\s+as)\s*(?:\w+\[)?["'`]?[\w.\-]+)"#,
        Keep::Named,
    ),
    shape(
        &["nvalid value "],
        r#"(\b[iI]nvalid value\s+)([^\s"'`]+)(\s+for\s+(?:configuration|property|parameter|key)\s+[\w.\-]+)"#,
        Keep::Named,
    ),
    // field 'password': rejected value [x]
    shape(
        &["ejected value [", "key value is (", "input_value="],
        r#"((?:'[\w.\-]+':?\s+rejected value \[|'[\w.\-]+'\.? The duplicate key value is \(|\n[\w.\-]+\n[^\n]*?\binput_value='))([^\])']+)()"#,
        Keep::Named,
    ),
    // dial tcp: lookup x@db, invalid port ":x" after host: what is left of a URL
    shape(
        &["lookup ", "invalid port "],
        r#"(\blookup\s+|invalid port\s+\\*":)([^\s@"\\]+)(@|\\*"\s+after host)"#,
        Keep::Around,
    ),
    // Credentials: admin / x, admin:x
    shape(
        &[" / ", "admin", "root", "postgres"],
        r#"((?:\b(?i:credentials?|login|user\w*)\s*[:=]\s*\S+\s+/\s+|(?:^|[\s"'=])(?:admin|administrator|root|postgres)[:/]))([^\s"'@/:]{8,})()"#,
        Keep::Random,
    ),
    // Password hashes
    shape(
        &["$2", "$5$", "$6$", "$1$", "$y$", "$apr1$", "$argon2"],
        r"\$(?:2[abxy]|1|5|6|y|apr1|argon2\w*)\$[\w./$=,+\-]{8,}",
        Keep::Nothing,
    ),
    shape(
        &["ConvertTo-SecureString"],
        r#"(ConvertTo-SecureString\s+(?:-String\s+)?["'])([^"']+)()"#,
        Keep::Around,
    ),
    shape(
        &["http -a", "https -a"],
        r#"(\bhttps?\s+-a\s+[^\s:]+:)([^\s"']+)()"#,
        Keep::Option,
    ),
    shape(
        &["\"Secret\"", "\\\"Secret\\"],
        r#"(\\*["'](?:d|stringD)ata\\*["']\s*:\s*\{)([^{}]*)()"#,
        Keep::Store,
    ),
    shape(
        &["hooks.slack.com"],
        r"(hooks\.slack\.com/(?:services|workflows)/)[\w/\-]+",
        Keep::Lead,
    ),
    shape(
        &["webhooks/"],
        r"((?:discord(?:app)?\.com)/api/(?:v\d+/)?webhooks/\d+/)[\w\-]+",
        Keep::Lead,
    ),
    shape(
        &[
            "webhookb2/",
            "office.com/webhook",
            "hooks.zapier.com",
            "open-apis/bot",
            "infura.io/v3/",
            "maker.ifttt.com",
            ".alchemy.com/v2/",
            "/api/hooks/",
        ],
        r"((?:webhook\.office\.com/webhookb2|outlook\.office\.com/webhook|hooks\.zapier\.com/hooks/catch|open-apis/bot/v2/hook|infura\.io/v3|maker\.ifttt\.com/trigger/\w+/with/key|\.alchemy\.com/v2|/api/hooks)/)[\w/@\-]+",
        Keep::Lead,
    ),
    // /reset-password/x, /verify-email/x
    shape(
        &["reset", "verify", "magic", "invite", "activate", "confirm"],
        r#"(/(?:reset[-_]?password|password[-_/]reset|verify[-_]?email|verify|magic[-_]?link|invite|activate|confirm)/)([^\s/"'<>?#]{10,})()"#,
        Keep::Random,
    ),
    // Cookie strings and session headers
    shape(
        &["sess", "Sess", "SESS", "sid"],
        r#"(?i)((?:^|[\s"'\[{,(])(?:(?:sessionid|sid|phpsessid)=)["']?)([^\s"';,&<>()\[\]{}]{8,})()"#,
        Keep::Random,
    ),
    // Authorization: Digest …, AWS4-HMAC-SHA256 …, X-Hub-Signature-256: sha256=x
    shape(
        &["Digest ", "AWS4-", "ub-Signature", "ub-signature"],
        r#"(\bDigest\s[^\n]*?\bresponse=\\*"|\bAWS4-[^\n]*?\bSignature=|(?i:x-hub-signature(?:-256)?)["']?\s*[:=]\s*["']?sha\d+=)([0-9A-Za-z]{8,})()"#,
        Keep::Around,
    ),
    // > PASS x, "AUTH" "default" "x", CONFIG SET requirepass x, a1 LOGIN bob x
    shape(
        &["PASS "],
        r#"((?:>|C:|")\s*PASS\s+)([^\s"\\]+)()"#,
        Keep::Around,
    ),
    shape(
        &["\"AUTH\"", "AUTH ", "LOGIN ", "requirepass"],
        r#"("AUTH"[\s,]+(?:"[^"]*"[\s,]+)?"|"requirepass"[\s,]+"|\bAUTH\s+(?:default\s+)?|\b\w+\s+LOGIN\s+\S+\s+"?)([^\s"\]]+)()"#,
        Keep::Random,
    ),
    // Workflow commands, a Wi-Fi code
    shape(&["::add-mask::"], r"(::add-mask::)[^\s]+", Keep::Lead),
    shape(&["WIFI:"], r"(WIFI:[^\n]*?\bP:)([^;\n]+)(;)", Keep::Around),
    // Telegram bot token
    shape(
        &[":AA"],
        r"(^|[^A-Za-z0-9])(?:bot)?\d{8,10}:AA[A-Za-z0-9_\-]{28,}",
        Keep::Lead,
    ),
    shape(
        &["\"", "'", "`"],
        r#"(["'`])([A-Za-z0-9+/]{40,}={0,2})(["'`])"#,
        Keep::Blob,
    ),
    // Card numbers and Thai citizen IDs, in their printed form
    shape(
        &["-", " "],
        r"\b()(\d{4}[ \-]\d{4}[ \-]\d{4}[ \-]\d{4}|3[47]\d{2}[ \-]\d{6}[ \-]\d{5})()\b",
        Keep::Card,
    ),
    shape(
        &["pan", "PAN", "card", "Card", "CARD"],
        r#"(?i)(\b(?:pan|\w*card\w*)\\*["']?\s*[:=]\s*\\*["']?)(\d{13,19})()\b"#,
        Keep::Card,
    ),
    shape(&["-"], r"\b\d-\d{4}-\d{5}-\d{2}-\d\b", Keep::Nothing),
];

/// What one pass over a text says about the shapes it can hold: most lines hold none.
pub(crate) struct Hints {
    /// One bit for each of [`SHAPES`], and above them the other steps that can have work
    pub bits: u64,
    pub digits: usize,
}

pub(crate) const INSERT: u64 = 1 << COUNT;
pub(crate) const UPDATE: u64 = INSERT << 1;
pub(crate) const CODED: u64 = INSERT << 2;
pub(crate) const PREFIX: u64 = INSERT << 3;

impl Hints {
    pub fn of(input: &str) -> Self {
        static WORDS: OnceLock<(AhoCorasick, Vec<u64>, [u64; 256])> = OnceLock::new();
        let (words, bits, single) = WORDS.get_or_init(|| {
            let leads: Vec<&str> = crate::PREFIXED.iter().map(|p| p.0).collect();
            let others = [&sql::INSERT[..], &sql::UPDATE, &["%", "\\", "&"], &leads];
            let needs = SHAPES.iter().map(|s| s.needs).chain(others).enumerate();
            let needs = needs.flat_map(|(i, n)| n.iter().map(move |n| (*n, 1u64 << i)));
            let mut single = [0; 256];
            for (n, bit) in needs.clone().filter(|(n, _)| n.len() == 1) {
                single[usize::from(n.as_bytes()[0])] |= bit;
            }
            let (words, bits): (Vec<&str>, _) = needs.filter(|(n, _)| n.len() > 1).unzip();
            let kind = Some(AhoCorasickKind::DFA);
            let search = AhoCorasick::builder().kind(kind).build(words);
            (search.expect("a few short words"), bits, single)
        });
        let mut found = 0;
        let mut digits = 0;
        for b in input.bytes() {
            found |= single[usize::from(b)];
            digits += usize::from(b.is_ascii_digit());
        }
        for m in words.find_overlapping_iter(input) {
            found |= bits[m.pattern().as_usize()];
        }
        Self {
            bits: found,
            digits,
        }
    }
}

impl Shape {
    pub fn mask<'a>(
        &self,
        input: &'a str,
        digits: usize,
        learned: &mut Vec<String>,
    ) -> Cow<'a, str> {
        let wanted = match self.keep {
            Keep::Blob => input.len() >= 42,
            Keep::Card => digits >= 13,
            Keep::Nothing if self.needs == ["-"] => digits >= 13,
            Keep::Store => files::is_secret_manifest(input),
            _ => true,
        };
        if !wanted {
            return Cow::Borrowed(input);
        }
        self.re
            .get_or_init(|| re(self.pattern))
            .replace_all(input, |c: &Captures| self.replace(c, learned))
    }

    fn replace(&self, c: &Captures, learned: &mut Vec<String>) -> String {
        let group = |i: usize| c.get(i).map_or("", |m| m.as_str());
        let v = group(2);
        let word = |b: u8| b.is_ascii_lowercase() || b == b'_';
        let harmless = value_is_harmless("password", v, true);
        let secret = match self.keep {
            Keep::Nothing | Keep::Lead => true,
            Keep::Around => !harmless,
            Keep::Random => {
                let mixed = v.bytes().skip(1).any(|b| b.is_ascii_uppercase())
                    && v.bytes().any(|b| b.is_ascii_lowercase());
                // token_type=Bearer expires_in=3600
                let pair = v.split_once('=').is_some_and(|(name, rest)| {
                    name.bytes().all(word) && !rest.is_empty() && rest != "="
                });
                !harmless && !pair && (has_digit(v) || v.contains('=') || mixed || odd_word(v))
            }
            Keep::Login => !(harmless || group(1).contains('[') && v.bytes().all(word)),
            // `-u 1000:1000` is a user and a group, `curl -b jar.txt` a file
            Keep::Option => {
                // Ports too: `-p 8080:80`
                let ids = v
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b':' | b'.'))
                    && (v.len() <= 5 || v.contains(':'));
                let lead = group(1).trim_end_matches(['"', '\'', ' ']);
                let cookie = lead.ends_with("-b") || lead.ends_with("--cookie");
                // `-print` is another option
                let glued = group(1).ends_with(['p', 'P', 'w']) && v.bytes().all(word);
                let glued = glued && !group(1).contains("mysql") && !group(1).contains("sshpass");
                !harmless && !ids && !glued && (!cookie || v.contains('='))
            }
            Keep::Named => {
                let name = match group(3) {
                    "" => {
                        let lead = group(1).trim_start().rsplit('\'').nth(1).unwrap_or("");
                        lead.split('\n').next().unwrap_or("")
                    }
                    after => after
                        .rsplit(['"', '\'', '`', ' ', '=', '['])
                        .next()
                        .unwrap_or(""),
                };
                is_secret_key(name) && !value_is_harmless(name, v, true)
            }
            Keep::Store => {
                static VALUE: OnceLock<Regex> = OnceLock::new();
                let value = VALUE.get_or_init(|| re(r#"(:\s*\\*["'])([^"'\\]+)"#));
                let data = value.replace_all(v, |c: &Captures| {
                    learn(&c[2], learned);
                    format!("{}{MASK}", &c[1])
                });
                return format!("{}{data}", group(1));
            }
            Keep::Blob => is_key_material(v),
            Keep::Card => is_payment_like(v),
        };
        if !secret {
            return c[0].to_string();
        }
        if !v.is_empty() {
            learn(v, learned);
        } else if self.keep == Keep::Lead {
            learned.extend(c[0].rsplit('/').next().map(str::to_string));
        }
        format!("{}{MASK}{}", group(1), group(3))
    }
}
