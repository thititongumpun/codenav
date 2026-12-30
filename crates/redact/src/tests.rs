use super::*;

const V: &str = "q7Rz0fKe1WbX9z";

/// Puts the fake secret where a line has a single `V`.
fn fill(line: &str) -> String {
    let letter = |c: Option<char>| c.is_some_and(char::is_alphabetic);
    let mut out = String::new();
    for (i, c) in line.char_indices() {
        let alone = !letter(out.chars().last()) && !letter(line[i + c.len_utf8()..].chars().next());
        match c {
            'V' if alone || line[..i].ends_with(" -p") || line[..i].ends_with("''s") => out += V,
            _ => out.push(c),
        }
    }
    out
}

fn masked(line: &str, style: Style) {
    let out = text(line, style);
    assert!(!out.contains(&V[..6]), "{style:?} leaks: {line} -> {out}");
    assert!(out.contains(MASK), "{line} -> {out}");
}

fn same(line: &str, style: Style) {
    assert_eq!(text(line, style), line, "{style:?}");
}

#[test]
fn named_values_in_logs() {
    for line in [
        "login failed password=V order=1",
        "error: DB_PASS=V",
        "config {\"accessToken\": \"V\", \"n\": 1}",
        r#"body {\"client_secret\":\"V\"}"#,
        r#"body {\\\"client_secret\\\":\\\"V\\\"}"#,
        "X-Api-Key: V",
        "Authorization: Token V",
        "authorization: Bearer V",
        "Cookie: sid=V; theme=dark",
        "Set-Cookie: sid=V; Path=/; HttpOnly",
        "run --password V --verbose",
        "run --db-password=V",
        r#"args ["--token", "V"]"#,
        r#"{"name":"DB_PASSWORD","value":"V"}"#,
        "<password>V</password>",
        r#"<add key="ApiToken" value="V"/>"#,
        "Server=db;User Id=app;Password=V;",
        "postgres://app:V@db/app",
        "redis://:V@cache:6379",
        "postgres://app:a/V@db/app",
        "https://V_abcdefgh@github.com/x.git",
        "GET /cb?access_token=V&x=1",
        "GET /x?X-Amz-Signature=V",
        "body grant=x&client_secret=V",
        "redirect password%3DV",
        "curl -u app:V https://x.test",
        "ALTER USER app PASSWORD 'V'",
        "CREATE USER app IDENTIFIED BY 'V'",
        "password=ab,V",
        r#""tokens": ["V", "V"]"#,
        "PGPASSWORD=V psql",
        "password=${DB_PASS:V}",
        "password=${DB_PASS:-V}",
        "x password: 'V",
        "a.kt:1 val db_password: String = \"V\"",
        "Authorization=V refused: V",
    ] {
        masked(&fill(line), Style::Log);
    }
    assert_eq!(
        text("login password=q7Rz0f, order=1 user=bob", Style::Log),
        "login password=<redacted>, order=1 user=bob"
    );
}

#[test]
fn named_literals_in_code() {
    for line in [
        r#"password = "V""#,
        r#"const apiKey: string = "V";"#,
        r#"private static final String JWT_SECRET = "V";"#,
        r#"const TOKEN: &str = "V";"#,
        r#"token := `V`"#,
        r#"config["password"] = 'V'"#,
        r#"headers: {"X-API-Key": "V"}"#,
        r#"os.Setenv("AUTH_TOKEN", "V")"#,
        r#"user.setPassword("V")"#,
        r#"if password == "V" {"#,
        r#"if (token.equals("V"))"#,
        r#"os.getenv("DB_PASSWORD", "V")"#,
        r#"password = """V""""#,
        r#"connect("mysql://root:V@db")"#,
        r#"fetch("https://x.test/a?api_key=V")"#,
        r#"dsn = "host=db password=V port=5432""#,
        r#"@Value("${db.password:V}") String p;"#,
    ] {
        masked(&fill(line), Style::Code);
    }
}

#[test]
fn provider_tokens_without_a_name() {
    // Built here, so that no scanner takes this file for a leak
    let r = "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8s9T0";
    let hex = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";
    let up = "A1B2C3D4E5F6G7H8";
    for token in [
        ["AK", "IA", up].concat(),
        ["AS", "IA", up].concat(),
        ["gh", "p_", r].concat(),
        ["github", "_pat_", r].concat(),
        ["glp", "at-", r].concat(),
        ["sk", "-proj-", r].concat(),
        ["sk", "_live_", r].concat(),
        ["xo", "xb-1234567890-", r].concat(),
        ["AI", "za", r].concat(),
        ["ya", "29.", r].concat(),
        ["GOC", "SPX-", r].concat(),
        ["EA", "A", r, r].concat(),
        ["np", "m_", r].concat(),
        ["S", "G.", &r[..22], ".", r].concat(),
        ["shp", "at_", hex].concat(),
        ["ey", "J", r, ".ey", "J", r, ".", r].concat(),
        ["12345678", "90:AA", &r[..33]].concat(),
        ["https://hooks.", "slack.com/services/", r].concat(),
        ["AK", "IA", "QWERTYUIOPASDFGH"].concat(),
        ["glp", "at-", "aQbWcEdRfTgYhUjIkOlP"].concat(),
    ] {
        for line in [format!("got {token} back"), format!("\"{token}\""), token] {
            let out = text(&line, Style::Code).into_owned();
            assert!(
                !out.contains(&line[line.len() - 8..]) || out.ends_with(" back"),
                "{out}"
            );
            assert!(
                out.contains(MASK) && !out.contains("D4e5") && !out.contains("4d5e"),
                "{out}"
            );
        }
    }
    // Cut off by another tool
    assert!(text(&["gh", "p_a1B2c3..."].concat(), Style::Log).contains(MASK));
}

#[test]
fn private_keys() {
    let body = "MIIEowIBAAKCAQEAx7s9Zk2Lq0vYt3uWn5RbJ8cHd1Fg6PiEo4TmXyQaSzUwVrB2";
    let (a, b) = (
        ["-----BEGIN RSA ", "PRIVATE KEY-----"].concat(),
        "-----END RSA PRIVATE KEY-----",
    );
    for block in [
        format!("dump {a}\n{body}\n{body}\n{b} done"),
        format!("dump {a}\n{body}"),
        format!("{a}\\n{body}\\n{b}"),
        body.to_string(),
        format!("x\n{body}\ny"),
        format!("  \"{body}\\n\" +"),
    ] {
        assert!(!text(&block, Style::Log).contains(&body[..10]), "{block}");
    }
}

#[test]
fn names_references_and_numbers_stay() {
    for line in [
        r#"password = os.getenv("DB_PASSWORD")"#,
        "const secret = process.env.JWT_SECRET;",
        "String password = getPassword();",
        r#"getToken("orders")"#,
        r#"q = "where token = " + quote(token) + " limit 1""#,
        r#"connect(host="db", password=pw, port=1)"#,
        r#"url = "/a?token=" + token"#,
        r#"@Value("${jwt.secret}") String secret;"#,
        r#"fetch("/api/v1/token/refresh")"#,
        r#"TOKEN_URL = "/oauth/token""#,
        r#"const token = "/api/token""#,
        r#"type: "password""#,
        "max_tokens = 4096",
        r#"primaryKey = "order_id""#,
        r#"cacheKey = "orders:all""#,
        "class TokenService {",
        r#"@Table("access_tokens")"#,
    ] {
        same(line, Style::Code);
    }
    for line in [
        "max_tokens: 4096 prompt_tokens=512 tokens: 90",
        "tests pass: 12 fail: 0",
        "invalid token: expired",
        "Authorization: denied for bob",
        "Basic authentication required",
        "password=${DB_PASSWORD}",
        "password: null",
        "password=${{ secrets.DB_PASSWORD }} next",
        "secretName: order-tls",
        "PWD=/home/app",
        "primary_key=17 sort_key=name keyboard=us",
        "commit 3f786850e387550fdab836ed7e6dc881de23001b",
        "sha256 e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        "id=550e8400-e29b-41d4-a716-446655440000",
        "GET http://host:8080/a?user=b@example.test 200",
        "where u.password = ? and u.token = :token",
        "ssh://git@github.com/x/y.git",
        "task-queue disk-usage risk-level",
        "2026-01-02 03:04:05 1234567890:1234",
    ] {
        same(line, Style::Log);
    }
}

#[test]
fn key_material_after_a_timestamp() {
    let body = "MIIEowIBAAKCAQEAx7s9Zk2Lq0vYt3uWn5RbJ8cHd1Fg6PiEo4TmXyQaSzUwVrB2";
    assert_eq!(
        text(&format!("2026-01-01T00:00:01Z INFO {body}"), Style::Log),
        "2026-01-01T00:00:01Z INFO <redacted>"
    );
}

#[test]
fn a_value_named_once_is_masked_in_the_whole_record() {
    let line = format!("token={V} rejected: {V}");
    assert!(!text(&line, Style::Log).contains(V));
}

#[test]
fn printed_card_and_citizen_numbers() {
    assert_eq!(
        text("card 4111 1111 1111 1111 ok", Style::Log),
        "card <redacted> ok"
    );
    same("code 4111 1111 1111 1112 ok", Style::Log);
    assert_eq!(text("id 1-2345-67890-12-3", Style::Log), "id <redacted>");
}

#[test]
fn secret_files_and_their_lines() {
    for f in [
        ".env",
        "a/.env.production",
        "prod.env",
        "id_rsa",
        "k/tls.key",
        "a/credentials.json",
        "secrets.yaml",
        "db-secret.yml",
        ".npmrc",
        "terraform.tfvars",
        "home/.kube/config",
        "C:\\x\\.env",
        "service-account-prod.json",
    ] {
        assert!(is_secret_file(f), "{f}");
    }
    for f in [
        ".env.example",
        "app.log",
        "secrets.md",
        "src/secret.rs",
        "token.ts",
        "id_rsa.pub",
        "environment.yaml",
        "secrets.example.yaml",
        "keyboard.json",
        "secret-rotation.log",
    ] {
        assert!(!is_secret_file(f), "{f}");
    }
    assert!(is_secret_source(
        "k8s/all.yaml",
        "a: 1\n---\nkind: Secret\ndata:\n"
    ));
    assert!(!is_secret_source("k8s/all.yaml", "kind: SecretStore\n"));

    let line = |s: &str| secret_source_line(&fill(s)).into_owned();
    assert_eq!(line("MYSTERY=V"), "MYSTERY=<redacted>");
    assert_eq!(line("  tls.crt: V"), "  tls.crt: <redacted>");
    assert_eq!(line("PORT=8080"), "PORT=8080");
    assert_eq!(line("APP_MODE=production"), "APP_MODE=production");
    assert_eq!(line("TOPIC=orders.created.v1"), "TOPIC=orders.created.v1");
    assert_eq!(
        line("DB=postgres://a:V@db/x"),
        "DB=postgres://a:<redacted>@db/x"
    );
}

#[test]
fn lines_of_a_file() {
    // The last line of `content`
    let line = |path: &str, content: &str| {
        let content = fill(content);
        let last = content.lines().count() - 1;
        FileMask::new(path, &content).line(last, content.lines().last().unwrap())
    };
    for (content, last) in [
        ("- name: DB_PASSWORD\n  value: V", "  value: <redacted>"),
        (
            "- name: DB_PASSWORD # x\n  value: \"V\"",
            "  value: \"<redacted>\"",
        ),
        ("- name: PORT\n  value: 80", "  value: 80"),
        ("kind: Secret\nx: V", "x: <redacted>"),
        ("password: |\n  V", "  <redacted>"),
        ("password: >- # x\n  a\n\n  V", "  <redacted>"),
        ("password: |\n  V\nport: 80", "port: 80"),
        ("description: |\n  text", "  text"),
    ] {
        assert_eq!(line("a.yaml", content), last, "{content}");
    }
    assert_eq!(line("a.toml", "password = \"\"\"\nV"), MASK);
    assert_eq!(
        line("a.toml", "password = \"\"\"\nV\"\"\""),
        "<redacted>\"\"\""
    );
    assert_eq!(
        line("a.toml", "password = \"\"\"\nV\n\"\"\"\nport = 80"),
        "port = 80"
    );
    assert_eq!(line("a.py", "TOKEN = '''V'''\nx = 1"), "x = 1");
    assert_eq!(
        line("a.ts", "const token = read(V)"),
        format!("const token = read({V})")
    );
    let secret = r#"{"kind":"Secret","metadata":{"name":"order"},"data":{"tls.key":"V"}}"#;
    assert!(!line("a.json", secret).contains(V));
}

#[test]
fn values_in_their_own_syntax() {
    for line in [
        "GET /login?sessionid=V&next=/ HTTP/1.1",
        "docker login -u app -p V registry.test",
        "mysql -u root -pV -e 'select 1'",
        "sshpass -p V ssh host",
        "redis-cli -h cache -a V ping",
        "curl -b \"sid=V\" https://example.test/",
        "curl -u 'app:two V words' https://example.test/",
        r#"["curl","-u","app:V"]"#,
        "jdbc:oracle:thin:app/V@db:1521/DEV",
        "dsn app:V@tcp(db:3306)/demo",
        "Server=db;UID=sa;PWD={V};Database=main",
        "User=me;Password=two V;Encrypt=True",
        r#"body={"token":{"value":"V"}}"#,
        r#"body={"value":"V","name":"DB_PASSWORD"}"#,
        "git clone https://V:x-oauth-basic@github.test/a.git",
        "rejected V for https://app:V@db.test",
        "X-Auth: V",
        r"password=hello\!V",
        r#"Cookie: sid=foo; other="V""#,
        "GET /?Signature=V&Expires=1740000333",
        "//registry.test/:_auth=V",
        r#"{"kind":"Secret","data":{"connection":"V"}}"#,
        r#""headers":[["X-Api-Key","V"]]"#,
        r#""auth":["user","V"]"#,
        "token=process.env.TOKEN || \"V\"",
        "<entry key=\"db.password\">V</entry>",
        "password=<redacted>:V",
        "password=$V",
    ] {
        masked(&fill(line), Style::Log);
    }
    for (line, gone) in [
        ("otp=123456 failed: 123456", "123456"),
        ("POST /api?access_token=blueberryjuice", "blueberry"),
        ("api_key=734851926", "734851926"),
        ("charge pan=4111111111111111", "4111"),
        ("paid with 3782 822463 10005", "3782"),
    ] {
        assert!(!text(line, Style::Log).contains(gone), "{line}");
    }
    for line in [
        r#"requests.get(url, auth=("admin", "V"))"#,
        r#"HTTPBasicAuth("app", "V")"#,
        r#"new UsernamePasswordCredentials("app", "V")"#,
        r#"req.SetBasicAuth("app", "V")"#,
        r#"password = "prefix" "V""#,
        r#"const token = "part-" + "V";"#,
        r#"const token = "part-" + id + "V";"#,
        r#"jwt.encode(payload, "V", algorithm="HS256")"#,
        r#"jwt.sign({ id: 1, role: "x" }, "V")"#,
        r#"createHmac("sha256", "V")"#,
        r#"@ConfigProperty(name="db.password", defaultValue="V")"#,
        r#"dbPassword := []byte("V")"#,
        r#"const token = process.env.TOKEN || "V";"#,
        r#"const token = prod ? "V" : "x""#,
        r#"const apiKey = process.env.API_KEY ?? "V";"#,
        r#"token = os.environ.get("X_CFG", "V")"#,
        r#"token = os.getenv("TOKEN") or "V""#,
        r#"connect(process.env.API_TOKEN || "V")"#,
        r#"connect(os.getenv("API_TOKEN") or "V")"#,
        r#"const secret = Buffer.from("V", "base64");"#,
        r##"let password = r#"V"#;"##,
        r#"let token = Some("V");"#,
        "ALTER USER app PASSWORD 'it''sV';",
        "ALTER USER app IDENTIFIED BY V;",
        "CREATE USER app WITH PASSWORD $$V$$;",
        "INSERT INTO users (login, password) VALUES ('bob', 'V'), ('eve', 'V');",
        "UPDATE users SET password = crypt('V', gen_salt('bf'));",
        r#"String[] tokens = {"V", "V"};"#,
    ] {
        masked(&fill(line), Style::Code);
    }
    assert!(text("const passcode = 834189;", Style::Code).contains(MASK));
    for line in [
        "ENV DB_PASSWORD V",
        "db.password V",
        "requirepass V",
        "password = two V",
    ] {
        masked(&fill(line), Style::Config);
    }
    assert_eq!(
        text(
            "INSERT INTO users (login, password) VALUES ('bob', 'x1');",
            Style::Code
        ),
        "INSERT INTO users (login, password) VALUES ('bob', '<redacted>');"
    );
}

#[test]
fn words_that_only_look_like_secrets_stay() {
    for line in [
        "ERROR invalid token: expired.",
        "GET /api/orders?key=created_at&sort=desc",
        "GET /api/search?hash=3f786850e387550fdab836ed7e6dc881de23001b",
        "tokens=2,048",
        "tokens=4096/8192",
        "tokens: input=512 output=225 total=737",
        "token_valid_until=2025-02-03T01:02:03Z",
        "password_retries=3",
        "password: too short",
        "password: must contain a digit",
        "password: validation failed",
        "password: minimum length 8",
        "token_type=Bearer expires_in=3600",
        "unexpected token=EOF",
        r#"password=System.getenv("DB_PASSWORD")"#,
        "docker run -u 1000:1000 app",
        "curl -b jar.txt https://example.test/",
        "the user was identified by the scanner",
        "insert into orders (id, name) values (1, 'bob')",
        "loaded com.example.orders.OrderServiceV2ConfigurationFactoryBeanPostProcessor",
    ] {
        same(line, Style::Log);
    }
    for line in [
        r#"const order = ["token", "order_id"];"#,
        r#"validate_token("order.create")"#,
        r#"{"kind":"Secret","metadata":{"name":"order"}}"#,
        r#"if token == x or name == "orders" {"#,
        r#"const label = token === null ? "Sign in" : "Sign out";"#,
        "const TOKEN_IDENT = 2580;",
        r#"<string name="password">Password</string>"#,
        r#"List<Token> a; if (b < c) return;"#,
        r#"const token = await login("orders", user);"#,
    ] {
        same(line, Style::Code);
    }
    same("password reset", Style::Config);
}

#[test]
fn values_beside_or_after_their_name() {
    for line in [
        "password for bob: V",
        "API key provided: V",
        "the new password is V",
        "invalid token (V)",
        "secrets=[V]",
        "user {name=[bob], password=[V]}",
        "password → V",
        "password：V",
        "รหัสผ่าน: V",
        "contraseña: V",
        "DPoP: V",
        "X-Shop-Signature: V",
        "Proxy-Authorization: Basic V",
        "%22password%22%3A%22V%22",
        r"{\u0022password\u0022:\u0022V\u0022}",
        "&quot;password&quot;:&quot;V&quot;",
        r#"Key (api_key, id)=(V, 1) already exists"#,
        "proxy app:V@mail.test:587",
        "echo V | docker login --password-stdin",
        "vault kv put secret/app password=V",
        "::add-mask::V",
        "PASS V",
        "[Note] A temporary password is generated for root@localhost: k;(V",
        "clave=V",
        "GET /reset-password/V",
    ] {
        masked(&fill(line), Style::Log);
    }
    for line in [
        r#"config.set("Jwt:Key", "V")"#,
        r#"os.getenv("TOKEN").orElse("V")"#,
        r#"user, password = "bob", "V""#,
        r#"val token by lazy { "V" }"#,
        r#"public string ApiKey { get; set; } = "V";"#,
        r#"new SecretKeySpec("V".getBytes(), "HmacSHA256")"#,
        r#"bcrypt.hashSync("V", 10)"#,
        r#"cy.get('[name="password"]').type("V")"#,
        r#"INSERT INTO users (login, password) SELECT 'bob', N'V';"#,
        r#"ConvertTo-SecureString "V" -AsPlainText -Force"#,
        r#"<ws:Password Type="x">V</ws:Password>"#,
        r#"new BasicAWSCredentials("app", "V")"#,
    ] {
        masked(&fill(line), Style::Code);
    }
}

#[test]
fn names_versions_and_types_stay() {
    for line in [
        "let ts = parse::<TokenStream>(\"a\")?;",
        r#"syn::token::Comma => "comma","#,
        "sk_X509_NAME_pop_free(names, X509_NAME_free);",
        r#"f(AS, AS_TOKEN, "mcp")"#,
        "fn sign(alg: &'static Algorithm, my_private_key: &PrivateKey) {",
        "fn read(key: &[u8], input: &[u8]) {}",
        r#""set-cookie-parser": "^3.1.2","#,
        r#""forget-password": "forget-password";"#,
        r#"ApiKeyLifecycleStateEnum = "ACTIVE""#,
        "* Arguments to pass into `func`.",
    ] {
        same(line, Style::Code);
    }
    for line in [
        "charge 9:12345>1234kW@250000V/9s",
        "- implement `Eq` for `CancellationToken` ([#8110])",
        "to pass '--unknown' as a value",
        "id-token: write",
        "token_coverage: 0.8888888888888888",
    ] {
        same(line, Style::Log);
    }
}

#[test]
fn a_secret_named_on_another_line_of_the_file() {
    for (path, content) in [
        ("a.yaml", "- value: V\n  name: DB_PASSWORD"),
        (
            "a.yaml",
            "- name: DB_PASSWORD\n  type: string\n  default: V",
        ),
        ("a.yaml", "jwt:\n  key: V"),
        ("a.toml", "[api_keys]\nacme = \"V\""),
        ("a.js", "user.setPassword(\n  \"V\"\n)"),
        ("a.js", "const jwt = {\n  secret: {\n    value: \"V\",\n"),
    ] {
        let content = fill(content);
        let mask = FileMask::new(path, &content);
        for (i, line) in content.lines().enumerate() {
            assert!(!mask.line(i, line).contains(V), "{path}: {content}");
        }
    }
    let mut below = Announced::default();
    assert_eq!(below.mask("Your new password is:"), None);
    assert_eq!(below.mask(""), None);
    assert_eq!(below.mask(&fill("  V")).as_deref(), Some("  <redacted>"));
    assert_eq!(below.mask(&fill("  V")), None);
}

#[test]
fn values_bound_to_a_statement_on_the_line_above() {
    for lines in [
        "[SQL: INSERT INTO users (email, password) VALUES (?, ?)]\n[parameters: ('b@x', 'V')]",
        "[SQL: INSERT INTO users (email, password) VALUES (%s, %s)]\n[parameters: ('b@x', 'V')]",
        "[SQL: UPDATE users SET password=? WHERE id = ?]\n[parameters: ('V', 7)]",
        "LOG:  statement: INSERT INTO users(email,password) VALUES ($1,$2)\nDETAIL:  parameters: $1 = 'b@x', $2 = 'V'",
    ] {
        let lines = fill(lines);
        let mut above = Announced::default();
        let shown: Vec<_> = lines.lines().map(|l| above.mask(l)).collect();
        let last = shown[1].as_deref().unwrap_or_default();
        assert!(last.contains(MASK) && !last.contains(&V[..6]), "{lines} -> {shown:?}");
        assert!(shown[0].is_none() && last.contains("arameters: "), "{shown:?}");
    }
    let mut above = Announced::default();
    above.mask("[SQL: INSERT INTO orders (id, name) VALUES (?, ?)]");
    assert_eq!(above.mask("[parameters: (7, 'q7Rz0fKe1WbX9z')]"), None);
}

/// Pieces of every syntax in random order, mixed with other alphabets.
#[test]
fn wide_spaces_between_brackets_are_spaces() {
    for space in [" ", "\u{85}", "\u{a0}", "\u{2028}", "\u{3000}"] {
        let line = format!("password: [{space}violethorsestone{space}]");
        let out = text(&line, Style::Log);
        assert!(!out.contains("violet"), "{line:?} -> {out:?}");
    }
}

#[test]
fn no_text_makes_it_panic() {
    #[rustfmt::skip]
    const PIECES: &[&str] = &[
        "password", "token", "api_key", "secret", "รหัสผ่าน", "重要", "é", "😀", "=", ":", "\"", "'", "`", "\\", "\\\"",
        "(", ")", "[", "]", "{", "}", "<", ">", "</", ",", ";", " ", "\n", "\t", "\r", "- ", "://", "@", "%", "%3", "%3D",
        "\\u00", "\\u0022", "&quot;", "&#", "$", "${", "$$", "::", "=>", "->", "INSERT INTO t (password) VALUES (",
        "UPDATE t SET password", "IDENTIFIED BY", "name: ", "value: ", "|", "\"\"\"", "'''", "kind: Secret", "data:",
        "Bearer ", "Basic ", "Authorization", "Cookie: ", "curl -u ", "-p", "--password", "export ", "eyJ", "sk-",
        "q7Rz0fKe1WbX9z", "4111 1111 1111 1111", "0", "x", "\u{a0}", "\u{85}", "\u{3000}", "<redacted>", "-----BEGIN ", "PRIVATE KEY-----", "N'", "''",
    ];
    let mut seed = 7u64;
    let mut next = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let rounds = std::env::var("FUZZ").map_or(3_000, |n| n.parse().unwrap());
    for _ in 0..rounds {
        let input: String = (0..=next(14)).map(|_| PIECES[next(PIECES.len())]).collect();
        for style in [Style::Code, Style::Log, Style::Config] {
            text(&input, style);
        }
        secret_source_line(&input);
        for path in ["a.yaml", "a.js", ".env"] {
            let mask = FileMask::new(path, &input);
            for (i, line) in input.lines().enumerate() {
                mask.line(i, line);
            }
        }
        let mut below = Announced::default();
        for line in input.lines() {
            below.mask(line);
            value(line, line, Style::Config);
        }
    }
}

/// A step is skipped by a look at the text before the first one masked it, so a mask must not bring
/// in a word that the look goes by.
#[test]
fn the_mask_holds_no_word_of_a_later_step() {
    let leads: Vec<&str> = PREFIXED.iter().map(|p| p.0).collect();
    for word in leads.iter().chain(&sql::INSERT).chain(&sql::UPDATE) {
        assert!(!MASK.contains(word), "{word}");
        assert!(!word.contains(['<', '>']), "{word}");
    }
}

#[test]
fn letters_that_fold_to_ascii_count_as_a_hint() {
    for word in [
        "TOKEN",
        "to\u{212a}en",
        "pa\u{17f}\u{17f}word",
        "\u{17f}ecret",
        "密码",
    ] {
        assert!(hint().is_match(word), "{word}");
    }
    assert!(!hint().is_match("plain text, ünïcödé"));
    let folds = Regex::new("(?i)[a-z]").unwrap();
    let odd: String = ('\u{80}'..=char::MAX)
        .filter(|c| folds.is_match(c.encode_utf8(&mut [0; 4])))
        .collect();
    assert_eq!(odd, "\u{17f}\u{212a}");
}

#[test]
fn a_source_file_is_no_secret_file_unless_it_is_an_env_file() {
    for path in ["a.java", "id_rsa.log", "secrets.TS", ".env/a.rs", "x\\a.go"] {
        assert!(!is_secret_file(path), "{path}");
    }
    for path in [".env.ts", "a/.ENV.log", "x\\.env.java", "a.java/.env.sh"] {
        assert!(is_secret_file(path), "{path}");
    }
}

#[test]
#[ignore = "timing, run by hand: cargo test --release -p redact -- --ignored --nocapture"]
fn build_time() {
    let t = std::time::Instant::now();
    name_re();
    hint();
    let a = t.elapsed();
    links();
    let b = t.elapsed();
    value_is_harmless("token", "abc1", true);
    let c = t.elapsed();
    mask_prefixed("", &mut vec![]);
    let d = t.elapsed();

    println!(
        "hint {a:?} links {b:?} harmless {c:?} prefixed {d:?} shapes {:?}",
        t.elapsed()
    );
    is_secret_file("x");
    println!("files {:?}", t.elapsed());
    let line = "2026-01-02 03:04:05 INFO request id=17 path=/api/orders status=200 took 12ms user agent curl";
    let t = std::time::Instant::now();
    for _ in 0..100_000 {
        std::hint::black_box(text(line, Style::Log));
    }
    println!("per plain line {:?}", t.elapsed() / 100_000);
}

#[test]
fn a_secret_after_a_shell_line_continuation_is_masked() {
    let content = "run: |\n  lamp login --user bob --password \\\n    warm8Glow3x --host lamps.test\n  lamp login --password \\\n    --host lamps.test\n  lamp build \\\n    plainword\n";
    let mask = FileMask::new("ship.yml", content);
    let out: Vec<String> = content.lines().enumerate().map(|(i, l)| mask.line(i, l)).collect();
    assert_eq!(out[2], format!("    {MASK} --host lamps.test"));
    assert_eq!(out[4], "    --host lamps.test");
    assert_eq!(out[6], "    plainword");
}

#[test]
fn a_password_in_a_url_whose_scheme_is_not_written_is_masked() {
    for (from, want) in [
        ("get(scheme + \"://bob:warm8Glow3x@\" + host)", "get(scheme + \"://bob:<redacted>@\" + host)"),
        ("get(f\"{scheme}://bob:warm8Glow3x@{host}/a\")", "get(f\"{scheme}://bob:<redacted>@{host}/a\")"),
        ("get(proto + \"//bob:warm8Glow3x@\" + host)", "get(proto + \"//bob:<redacted>@\" + host)"),
        ("get(`${proto}//bob:warm8Glow3x@${host}/a`)", "get(`${proto}//bob:<redacted>@${host}/a`)"),
    ] {
        assert_eq!(text(from, Style::Code), want);
    }
    for plain in ["see ://host:80/a@b", "f\"{scheme}://{user}:{password}@{host}\"", "a: //x:y", "\"//cdn.test:80/a@b\"", "// todo:bob@x"] {
        assert_eq!(text(plain, Style::Code), plain);
    }
}
