use flate2::write::GzEncoder;
use flate2::Compression;
use serde_json::Value;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_lognav"))
}

fn write_file(dir: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let p = dir.join(name);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&p, bytes).unwrap();
    p
}

fn gzip_bytes(data: &[u8]) -> Vec<u8> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

#[test]
fn test_json_array_streaming_and_bom_and_singleton_priority() {
    let tmp = TempDir::new().unwrap();
    let mut items = Vec::new();
    let base_ts: i64 = 1_798_100_000_000;
    // 30 repeated errors + 1 singleton rare error + fat field + benign records
    for i in 0..30 {
        items.push(serde_json::json!({
            "time": base_ts + i * 1000,
            "event": "net",
            "what": "poll",
            "ok": false,
            "err": "ConnectionRefused",
            "b64": "A".repeat(400),
            "empty_field": null
        }));
    }
    // Singleton error at 1-based row #31 with fat dump field
    items.push(serde_json::json!({
        "time": base_ts + 400_000, // 370s gap > 300s!
        "event": "ev",
        "ok": false,
        "err": "SocketTimeoutException",
        "dump": "Z".repeat(600)
    }));
    // Timestamp reversal at row #32
    items.push(serde_json::json!({
        "time": base_ts + 395_000,
        "event": "trip",
        "what": "ok",
        "err": null,
        "error": "",
        "msg": "finished with 0 errors"
    }));

    let mut content = vec![0xEF, 0xBB, 0xBF]; // UTF-8 BOM
    content.extend_from_slice(serde_json::to_string(&items).unwrap().as_bytes());
    let path = write_file(tmp.path(), "rows.json", &content);

    // Run `lognav map`
    let out = bin()
        .args(["map", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.len() <= 4096);
    assert!(stdout.contains("records=32"), "got:\n{stdout}");
    assert!(stdout.contains("ts=time"), "got:\n{stdout}");
    assert!(stdout.contains("reversals=1"), "got:\n{stdout}");
    assert!(stdout.contains("gaps>300s=1"), "got:\n{stdout}");
    assert!(stdout.contains("SocketTimeoutException"), "got:\n{stdout}");
    assert!(
        stdout.contains("#31"),
        "expected 1-based #31 handle:\n{stdout}"
    );

    // Singleton error MUST appear BEFORE repeated 30x error
    let pos_single = stdout.find("SocketTimeoutException").unwrap();
    let pos_rep = stdout.find("ConnectionRefused").unwrap();
    assert!(
        pos_single < pos_rep,
        "singleton should come before repeated error:\n{stdout}"
    );

    // Fat fields detected in SHAPES
    assert!(stdout.contains("b64~"), "fat field b64 missing:\n{stdout}");

    // Smart de-bloat in `show`: omits null, shrinks >160B field to `<dump 600B>`
    let handle = format!("{}#31", path.to_str().unwrap());
    let show_out = bin().args(["show", &handle]).output().unwrap();
    assert!(show_out.status.success());
    let show_str = String::from_utf8(show_out.stdout).unwrap();
    assert!(show_str.contains("<dump 600B>"), "got:\n{show_str}");

    // `show --field dump` reveals full unshrunk field
    let field_out = bin()
        .args(["show", &handle, "--field", "dump"])
        .output()
        .unwrap();
    assert!(field_out.status.success());
    let field_str = String::from_utf8(field_out.stdout).unwrap();
    assert!(field_str.contains(&"Z".repeat(600)), "got:\n{field_str}");

    // `show --full` disables de-bloat
    let full_out = bin().args(["show", &handle, "--full"]).output().unwrap();
    assert!(full_out.status.success());
    let full_str = String::from_utf8(full_out.stdout).unwrap();
    assert!(full_str.contains(&"Z".repeat(600)));

    // Visible alias `scan` works
    let scan_out = bin()
        .args(["scan", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(scan_out.status.success());
}

#[test]
fn test_jsonl_nul_corruption_resync_and_no_trailing_newline() {
    let tmp = TempDir::new().unwrap();
    let mut data = Vec::new();
    data.extend_from_slice(br#"{"time":1700000001000,"level":"INFO","msg":"first"}"#);
    data.push(b'\n');
    // 122 NUL bytes on line 2!
    data.extend_from_slice(&[0u8; 122]);
    data.push(b'\n');
    // Truncated invalid JSON on line 3
    data.extend_from_slice(br#"{"time":1700000002000,"broken":"#);
    data.push(b'\n');
    // Valid line 4 WITHOUT trailing newline!
    data.extend_from_slice(br#"{"time":1700000003000,"level":"ERROR","msg":"after corrupt"}"#);

    let path = write_file(tmp.path(), "all.jsonl", &data);
    let out = bin()
        .args(["map", "--json", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["records"].as_u64(), Some(2));
    assert_eq!(v["skipped"]["corrupt"].as_u64(), Some(2));
    assert!(v["first_corrupt"].as_str().unwrap().contains(":2"));
    assert_eq!(v["signals"].as_array().unwrap().len(), 1);
    assert!(v["signals"][0]["first"].as_str().unwrap().ends_with(":4"));
}

#[test]
fn test_no_false_positives_on_benign_error_fields_and_text() {
    let tmp = TempDir::new().unwrap();
    let jsonl = [
        r#"{"time":1700000001000,"level":"INFO","err":null,"error":"","ok":true,"msg":"ok"}"#,
        r#"{"time":1700000002000,"level":"INFO","error":false,"errors":0,"msg":"completed with 0 errors"}"#,
        r#"{"time":1700000003000,"level":"INFO","err":0,"msg":"errors: 0, fail=0, err=0"}"#,
        r#"{"time":1700000004000,"level":"INFO","msg":"user was warned about quota"}"#,
        r#"{"time":1700000005000,"level":"INFO","status":200,"errors":[],"exception":null}"#,
    ]
    .join("\n");
    let path = write_file(tmp.path(), "benign.jsonl", jsonl.as_bytes());
    let out = bin()
        .args(["map", "--json", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["records"].as_u64(), Some(5));
    assert_eq!(
        v["signal_hits_total"].as_u64(),
        Some(0),
        "false positive signals: {v}"
    );
}

#[test]
fn test_plaintext_brackets_not_json_array_cr_ansi_and_stacktraces() {
    let tmp = TempDir::new().unwrap();
    let content = concat!(
        "[INFO] starting service\r\n",
        "[2026-11-21] \x1b[32mprogress: 10%\x1b[0m\rINFO  - progress: 50%\rINFO  - progress: 100%\n",
        "ERROR - java.lang.RuntimeException: boom\n",
        "\tat com.example.App.run(App.java:42)\n",
        "Caused by: java.io.IOException: disk full\n",
        "\tat com.example.Store.write(Store.java:18)\n",
        "INFO - Python run starting\n",
        "Traceback (most recent call last):\n",
        "  File \"main.py\", line 10, in <module>\n",
        "    run()\n",
        "ValueError: invalid widget\n",
        "thread 'main' panicked at src/lib.rs:9:5:\n",
        "  index out of bounds\n",
        "stack backtrace:\n",
        "   0: std::panicking::begin_panic\n",
        "INFO - finished with 0 errors\n"
    );
    let path = write_file(tmp.path(), "mixed.log", content.as_bytes());

    let out = bin()
        .args(["map", "--json", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let sigs = v["signals"].as_array().unwrap();
    let joined = serde_json::to_string(sigs).unwrap();
    assert!(joined.contains("RuntimeException"), "sigs: {joined}");
    assert!(joined.contains("ValueError"), "sigs: {joined}");
    assert!(joined.contains("panicked at"), "sigs: {joined}");
    // "0 errors" must NOT produce a signal
    assert!(
        !joined.contains("finished with"),
        "false positive: {joined}"
    );

    // Verify Java stacktrace stayed attached to its parent line (:3)
    let show_handle = format!("{}:3", path.to_str().unwrap());
    let show = bin().args(["show", &show_handle]).output().unwrap();
    assert!(show.status.success());
    let show_str = String::from_utf8(show.stdout).unwrap();
    assert!(
        show_str.contains("Caused by: java.io.IOException: disk full"),
        "got:\n{show_str}"
    );
}

#[test]
fn test_logcat_interleaved_pid_tid_stacktraces() {
    let tmp = TempDir::new().unwrap();
    let content = concat!(
        "12-27 10:00:01.100  1000  1001 E AndroidRuntime: FATAL EXCEPTION: main\n",
        "12-27 10:00:01.105  2000  2001 I Heartbeat: ping ok\n",
        "12-27 10:00:01.110  1000  1001 E AndroidRuntime: \tat com.app.Main.onCreate(Main.java:12)\n",
        "12-27 10:00:01.115  1000  1001 E AndroidRuntime: Caused by: java.lang.NullPointerException: missing ctx\n",
        "12-27 10:00:01.200  1000  1001 I MainActivity: resumed\n"
    );
    let path = write_file(tmp.path(), "logcat.txt", content.as_bytes());
    let out = bin()
        .args([
            "q",
            "--json",
            "-w",
            "tag=AndroidRuntime",
            path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["matches"].as_u64(), Some(1));
    let rec_str = v["records"][0]["record"].as_str().unwrap();
    assert!(rec_str.contains("NullPointerException"), "got: {rec_str}");
    assert!(
        !rec_str.contains("Heartbeat"),
        "interleaved thread leaked: {rec_str}"
    );
}

#[test]
fn test_zip_nested_gz_binary_skip_and_dedupe() {
    let tmp = TempDir::new().unwrap();

    // Loose file
    let notif = b"{\"time\":1700000001000,\"event\":\"notif\",\"msg\":\"hello\"}\n";
    write_file(tmp.path(), "notif-123.jsonl", notif);

    // Concatenated multi-member gzip content for nested zip -> gz -> logcat
    let mut multi_gz = gzip_bytes(b"12-27 10:00:01.000  100  101 I TagA: part one\n");
    multi_gz.extend_from_slice(&gzip_bytes(
        b"12-27 10:00:02.000  100  101 E TagA: part two OutOfMemoryError\n",
    ));

    // Create zip containing: duplicate notif-123.jsonl, nested logcat.txt.gz, and binary .apk.3of5 + .png
    let zip_path = tmp.path().join("seg-123.zip");
    {
        let f = File::create(&zip_path).unwrap();
        let mut zw = ZipWriter::new(f);
        let opts = SimpleFileOptions::default();

        zw.start_file("notif-123.jsonl", opts).unwrap();
        zw.write_all(notif).unwrap();

        zw.start_file("nested/logcat.txt.gz", opts).unwrap();
        zw.write_all(&multi_gz).unwrap();

        zw.start_file("base.apk.3of5", opts).unwrap();
        zw.write_all(&[0u8, 1, 2, 3, 4, 5]).unwrap();

        zw.start_file("thumb.png", opts).unwrap();
        zw.write_all(b"\x89PNG\r\n\x1a\nfake").unwrap();

        zw.finish().unwrap();
    }

    // Default dedupe ON: notif-123.jsonl is NOT double-counted; 2 binaries skipped; nested gz read!
    let out = bin()
        .args(["map", "--json", tmp.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["streams"].as_u64(), Some(2), "v={v}");
    assert_eq!(v["records"].as_u64(), Some(3), "v={v}"); // 1 notif + 2 multi-gz logcat lines
    assert_eq!(v["skipped"]["dup"].as_u64(), Some(1), "v={v}");
    assert_eq!(v["skipped"]["binary"].as_u64(), Some(2), "v={v}");
    let sig_handle = v["signals"][0]["first"].as_str().unwrap();
    assert_eq!(
        sig_handle, "seg-123.zip!nested/logcat.txt.gz:2",
        "expected clean relative handle, got sig_handle={sig_handle}"
    );

    // `show` works with BOTH relative handle (from root dir) AND absolute handle!
    let show_rel = bin()
        .current_dir(tmp.path())
        .args(["show", sig_handle])
        .output()
        .unwrap();
    assert!(show_rel.status.success());
    assert!(String::from_utf8(show_rel.stdout)
        .unwrap()
        .contains("OutOfMemoryError"));

    let abs_handle = format!("{}/{sig_handle}", tmp.path().display());
    let show_abs = bin().args(["show", &abs_handle]).output().unwrap();
    assert!(show_abs.status.success());
    assert!(String::from_utf8(show_abs.stdout)
        .unwrap()
        .contains("OutOfMemoryError"));

    // `--no-dedupe` counts both loose + zipped notif-123.jsonl
    let nod = bin()
        .args(["map", "--json", "--no-dedupe", tmp.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert!(nod.status.success());
    let vn: Value = serde_json::from_slice(&nod.stdout).unwrap();
    assert_eq!(vn["records"].as_u64(), Some(4));
    assert_eq!(vn["skipped"]["dup"].as_u64(), Some(0));
}

#[test]
fn test_q_around_out_of_order_timestamps_where_changes_and_no_noise() {
    let tmp = TempDir::new().unwrap();
    // Notice record #15 has an OUT-OF-ORDER timestamp right next to anchor #2!
    let mut lines = Vec::new();
    lines.push(
        r#"{"time":1700000000000,"state":"IDLE","meta":{"code":200},"msg":"start"}"#.to_string(),
    );
    lines.push(
        r#"{"time":1700000010000,"state":"RUN","meta":{"code":500},"msg":"anchor boom"}"#
            .to_string(),
    );
    for i in 0..12 {
        lines.push(format!(
            r#"{{"time":{},"state":"RUN","meta":{{"code":200}},"msg":"heartbeat {}"}}"#,
            1700000060000i64 + i * 1000,
            i
        ));
    }
    // Line 15: far in file order, but timestamp is 1700000011000 (1s after anchor!)
    lines.push(r#"{"time":1700000011000,"state":"ERR","meta":{"code":502},"msg":"late out-of-order peer"}"#.to_string());
    lines.push(
        r#"{"time":1700000090000,"state":"IDLE","meta":{"code":200},"msg":"recovered"}"#
            .to_string(),
    );

    let path = write_file(tmp.path(), "events.jsonl", lines.join("\n").as_bytes());
    let anchor = format!("{}:2", path.to_str().unwrap());

    // 2-pass `--around` MUST catch line 15 even though it is 13 lines later!
    let out = bin()
        .args([
            "q",
            "--around",
            &anchor,
            "--window",
            "5s",
            "--json",
            path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["matches"].as_u64(), Some(2), "v={v}");
    let body = serde_json::to_string(&v).unwrap();
    assert!(
        body.contains("late out-of-order peer"),
        "missed out-of-order ts: {body}"
    );

    // `-w` dot-path + numeric >=
    let w_out = bin()
        .args([
            "q",
            "-w",
            "meta.code>=500",
            "--count",
            path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(w_out.status.success());
    assert!(String::from_utf8(w_out.stdout)
        .unwrap()
        .contains("matches=2"));

    // `--changes state` emits transitions + flap summary
    let ch_out = bin()
        .args(["q", "--changes", "state", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(ch_out.status.success());
    let ch_str = String::from_utf8(ch_out.stdout).unwrap();
    assert!(ch_str.contains("transitions=3"), "got:\n{ch_str}");
    assert!(ch_str.contains("IDLE -> RUN"), "got:\n{ch_str}");
    assert!(ch_str.contains("RUN -> ERR"), "got:\n{ch_str}");
    assert!(ch_str.contains("ERR -> IDLE"), "got:\n{ch_str}");

    // `--no-noise` mutes the 12 repetitive heartbeats while keeping errors!
    let nn_out = bin()
        .args(["q", "--no-noise", "--json", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(nn_out.status.success());
    let nn_v: Value = serde_json::from_slice(&nn_out.stdout).unwrap();
    assert_eq!(nn_v["muted"].as_u64(), Some(12), "nn_v={nn_v}");
    let nn_s = serde_json::to_string(&nn_v).unwrap();
    assert!(nn_s.contains("anchor boom"));
    assert!(nn_s.contains("late out-of-order peer"));

    // Visible alias `slice` works
    let sl_out = bin()
        .args(["slice", "anchor", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(sl_out.status.success());
    assert!(String::from_utf8(sl_out.stdout)
        .unwrap()
        .contains("anchor boom"));
}

#[test]
fn test_redaction_budget_valid_json_utf8_broken_pipe_and_missing_path() {
    let tmp = TempDir::new().unwrap();
    let jsonl = concat!(
        r#"{"time":1700000001000,"api_key":"supersecret123","authorization":"Bearer eyJhbGciOiJIUzI1NiJ9.abcdef","msg":"aws AKIAIOSFODNN7EXAMPLE gh ghp_1234567890abcdefghij123456 sk_live_abcdefghijklmnop1234 user alice@example.com ip 192.168.1.55 mac aa:bb:cc:dd:ee:ff gps 13.7563, 100.5018 ภาษาไทยทดสอบ🚀"}"#,
        "\n",
        r#"{"time":1700000002000,"msg":"second ภาษาไทยทดสอบ🚀 record"}"#,
        "\n"
    );
    let path = write_file(tmp.path(), "sec.jsonl", jsonl.as_bytes());

    // Default redaction ON: secrets redacted, PII NOT redacted yet
    let out = bin()
        .args(["q", "--full", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let s = String::from_utf8(out.stdout).unwrap();
    assert!(!s.contains("supersecret123"), "leaked api_key:\n{s}");
    assert!(!s.contains("eyJhbGciOiJIUzI1NiJ9"), "leaked bearer:\n{s}");
    assert!(!s.contains("AKIAIOSFODNN7EXAMPLE"), "leaked aws:\n{s}");
    assert!(!s.contains("ghp_1234567890"), "leaked ghp:\n{s}");
    assert!(!s.contains("sk_live_"), "leaked sk:\n{s}");
    assert!(s.contains("<redacted>"));
    assert!(s.contains("alice@example.com")); // PII opt-in

    // `--redact-pii` redacts IP/MAC/email/GPS
    let pii = bin()
        .args(["q", "--full", "--redact-pii", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(pii.status.success());
    let ps = String::from_utf8(pii.stdout).unwrap();
    assert!(!ps.contains("alice@example.com"));
    assert!(!ps.contains("192.168.1.55"));
    assert!(!ps.contains("aa:bb:cc:dd:ee:ff"));
    assert!(!ps.contains("13.7563, 100.5018"));
    assert!(ps.contains("<email>"));
    assert!(ps.contains("<ip>"));
    assert!(ps.contains("<mac>"));
    assert!(ps.contains("<gps>"));

    // `--no-redact` is for a person at a terminal: an agent reads a pipe
    let nr = bin()
        .args(["q", "--full", "--no-redact", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(nr.status.code(), Some(2));
    assert!(nr.stdout.is_empty());

    // Tight `--budget-bytes 180` with `--json` MUST remain valid UTF-8 and valid JSON <= 180B
    let jb = bin()
        .args([
            "q",
            "--json",
            "--budget-bytes",
            "180",
            path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(jb.status.success());
    let jstr = String::from_utf8(jb.stdout).unwrap();
    let trimmed = jstr.trim_end_matches('\n');
    assert!(trimmed.len() <= 180, "len={} str={trimmed}", trimmed.len());
    let parsed: Value =
        serde_json::from_str(trimmed).expect("must be valid JSON under tight budget");
    assert_eq!(parsed["truncated"].as_bool(), Some(true));

    // Tight `--budget-bytes 150` in text mode never splits multi-byte Thai/emoji UTF-8
    let tb = bin()
        .args(["q", "--budget-bytes", "150", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(tb.status.success());
    let tstr = String::from_utf8(tb.stdout).expect("must be valid UTF-8");
    assert!(tstr.trim_end_matches('\n').len() <= 150);

    // Missing path exits with code 2
    let miss = bin()
        .args(["map", "/nonexistent/path/xyz.log"])
        .output()
        .unwrap();
    assert_eq!(miss.status.code(), Some(2));

    // BrokenPipe exits cleanly with code 0
    let mut big = String::new();
    for i in 0..2000 {
        big.push_str(&format!("{{\"i\":{i},\"msg\":\"line number {i}\"}}\n"));
    }
    let big_path = write_file(tmp.path(), "big.jsonl", big.as_bytes());
    let mut child = bin()
        .args(["q", "--full", big_path.to_str().unwrap()])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Immediately drop stdout to trigger BrokenPipe when child writes
    drop(child.stdout.take());
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(0), "BrokenPipe must exit 0");
}

#[test]
fn test_relative_handles_and_structured_signal_priority_in_map() {
    let tmp = TempDir::new().unwrap();
    let deep = tmp.path().join("nested_bundle");
    fs::create_dir_all(deep.join("l1227")).unwrap();

    // Create 30 noisy generic logcat E singletons that sort alphabetically before `rows.json`
    let mut logcat = String::new();
    for i in 1..=30 {
        logcat.push_str(&format!(
            "12-27 10:00:{:02}.100  1000  1001 E GenericSensorTag{i}: minor sensor glitch kind_{i}\n",
            i
        ));
    }
    write_file(&deep, "a_logcat.txt", logcat.as_bytes());

    // Create structured exceptions in `l1227/rows.json`
    let rows = serde_json::json!([
        {"time": 1798100001000i64, "event": "db", "ok": false, "err": "DeadlockDetectedException"},
        {"time": 1798100002000i64, "event": "tls", "ok": false, "err": "TlsHandshakeExpiredException"}
    ]);
    write_file(
        &deep,
        "l1227/rows.json",
        serde_json::to_string(&rows).unwrap().as_bytes(),
    );

    let out = bin()
        .args(["map", deep.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.len() <= 4096);

    // Relative handles: `l1227/rows.json#1`, NOT `/tmp/.../nested_bundle/l1227/rows.json#1` in SIGNALS
    assert!(
        stdout.contains("@l1227/rows.json#1"),
        "expected clean relative handle:\n{stdout}"
    );
    let sig_section = stdout
        .split("SIGNALS")
        .nth(1)
        .unwrap()
        .split("SHAPES")
        .next()
        .unwrap();
    assert!(
        !sig_section.contains(tmp.path().to_str().unwrap()),
        "absolute temp path leaked into SIGNALS:\n{sig_section}"
    );

    // Structured exceptions MUST rank ahead of generic logcat E lines!
    let pos_deadlock = sig_section.find("DeadlockDetectedException").unwrap();
    let pos_tls = sig_section.find("TlsHandshakeExpiredException").unwrap();
    let pos_generic = sig_section.find("minor sensor glitch").unwrap();
    assert!(
        pos_deadlock < pos_generic && pos_tls < pos_generic,
        "structured exceptions must precede generic logcat lines:\n{sig_section}"
    );

    // Single-file `q` uses basename handle `rows.json#1`
    let single_file = deep.join("l1227/rows.json");
    let q_out = bin()
        .args(["q", "-w", "ok=false", single_file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(q_out.status.success());
    let q_str = String::from_utf8(q_out.stdout).unwrap();
    assert!(
        q_str.contains("rows.json#1"),
        "expected basename handle:\n{q_str}"
    );
    assert!(
        !q_str.contains(tmp.path().to_str().unwrap()),
        "absolute path leaked into single-file q:\n{q_str}"
    );
}

#[test]
fn test_map_min_level_filters_shapes_and_rust_panic_not_ipv6() {
    let tmp = TempDir::new().unwrap();
    let content = concat!(
        "warning: use of deprecated function old_api\n",
        "warning: unused variable x\n",
        "warning: dead_code in helper\n",
        "INFO - build step 1\n",
        "thread 'worker' panicked at src/handler.rs:142:9:\n",
        "  called Option::unwrap() on a None value\n",
    );
    let path = write_file(tmp.path(), "build.log", content.as_bytes());

    let out = bin()
        .args(["map", "--min-level", "E", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();

    // Rust panic location must NOT be masked as `<ipv6>`
    assert!(
        !stdout.contains("<ipv6>"),
        "Rust panic line:col wrongly masked as <ipv6>:\n{stdout}"
    );
    assert!(stdout.contains("src/handler.rs:"), "got:\n{stdout}");

    // SHAPES must NOT contain `warning: deprecated` or `WARN` when `--min-level E` is set!
    let shapes_section = stdout.split("SHAPES").nth(1).unwrap();
    assert!(
        !shapes_section.contains("deprecated") && !shapes_section.contains("WARN"),
        "benign warnings polluted SHAPES under --min-level E:\n{shapes_section}"
    );
}

#[test]
fn test_compose_iso8601_and_real_no_noise_around() {
    let tmp = TempDir::new().unwrap();
    let mut lines = Vec::new();
    // 5 noisy services emitting 30 repetitive INFO lines each (150 lines total, each 20% > 3% & >= 20)
    // Plus 1 WARN and 1 ERROR anchor right in the middle!
    let services = ["nginx-1", "metrics-1", "health-1", "cache-1", "queue-1"];
    let mut sec = 0u32;
    for round in 0..30 {
        for svc in &services {
            let m = sec / 60;
            let s = sec % 60;
            lines.push(format!(
                "{svc} | 2026-12-29T10:{m:02}:{s:02}.100Z INFO [worker-1] com.acme.Probe - GET /health 200 {}ms",
                round % 5 + 1
            ));
            sec += 1;
        }
        if round == 15 {
            // Insert WARN and ERROR anchor at 10:01:20
            lines.push(
                "api-1 | 2026-12-29T10:01:19.500Z WARN [http-nio-8080-exec-3] com.acme.DbPool - pool usage 95%".to_string()
            );
            lines.push(
                "api-1 | 2026-12-29T10:01:20.000Z ERROR [http-nio-8080-exec-4] com.acme.Payment - java.lang.OutOfMemoryError: Metaspace".to_string()
            );
        }
    }

    let path = write_file(tmp.path(), "compose.log", lines.join("\n").as_bytes());
    let anchor_line = 16 * 5 + 2; // 1-based line of OOM anchor
    let anchor = format!("compose.log:{anchor_line}");

    // 1. `map` extracts exact timestamps (span!) and full exception name without truncation
    let map_out = bin()
        .args(["map", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(map_out.status.success());
    let map_str = String::from_utf8(map_out.stdout).unwrap();
    assert!(
        map_str.contains("span: 2026-12-29T10:00:00.100Z"),
        "Compose timestamps not parsed:\n{map_str}"
    );
    assert!(
        map_str.contains("api-1 java.lang.OutOfMemoryError: Metaspace"),
        "Exception signature truncated:\n{map_str}"
    );

    // 2. `q --around <anchor> --window 10s --no-noise` mutes noisy INFO templates via pass-1
    //    while preserving BOTH the WARN and the ERROR anchor!
    let q_out = bin()
        .args([
            "q",
            "--around",
            &anchor,
            "--window",
            "10s",
            "--no-noise",
            path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        q_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&q_out.stderr)
    );
    let q_str = String::from_utf8(q_out.stdout).unwrap();
    assert!(q_str.contains("muted="), "expected noise muted:\n{q_str}");
    assert!(
        q_str.contains("pool usage 95%"),
        "WARN must NEVER be muted:\n{q_str}"
    );
    assert!(
        q_str.contains("OutOfMemoryError: Metaspace"),
        "anchor must NEVER be muted:\n{q_str}"
    );
    assert!(
        !q_str.contains("GET /health"),
        "noisy INFO templates should be suppressed:\n{q_str}"
    );
}

#[test]
fn test_anchor_centered_budget_packing_in_q_around() {
    let tmp = TempDir::new().unwrap();
    let base_ts: i64 = 1_700_000_100_000; // t = 100.0s (anchor time)
    let mut lines = Vec::new();

    // 120 bulky INFO lines from t = 95.0s..99.8s (~15 KB total, way above 1800B budget!)
    for i in 0..120 {
        let ts = base_ts - 5_000 + i * 40;
        lines.push(format!(
            r#"{{"time":{ts},"level":"INFO","seq":{i},"msg":"early filler payload {i} padding_padding_padding_padding_padding"}}"#
        ));
    }
    // 1 WARN record at t = 96.5s (line 121)
    lines.push(format!(
        r#"{{"time":{},"level":"WARN","msg":"CRITICAL_PRE_WARN_SIGNAL"}}"#,
        base_ts - 3_500
    ));
    // Anchor ERROR record at t = 100.0s (line 122)
    let anchor_line = lines.len() + 1;
    lines.push(format!(
        r#"{{"time":{base_ts},"level":"ERROR","msg":"ANCHOR_ROOT_CAUSE_BOOM"}}"#
    ));
    // 40 post-anchor INFO lines from t = 100.1s..104.0s
    for i in 0..40 {
        let ts = base_ts + 100 + i * 100;
        lines.push(format!(
            r#"{{"time":{ts},"level":"INFO","seq":{},"msg":"post filler {i} padding_padding_padding_padding"}}"#,
            200 + i
        ));
    }
    // Late out-of-order INFO record at the very end of the file with timestamp t = 100.05s!
    lines.push(format!(
        r#"{{"time":{},"level":"INFO","msg":"OUT_OF_ORDER_DISPLACED_PEER"}}"#,
        base_ts + 50
    ));

    let path = write_file(tmp.path(), "window.jsonl", lines.join("\n").as_bytes());
    let anchor = format!("window.jsonl:{anchor_line}");

    let out = bin()
        .args([
            "q",
            "--around",
            &anchor,
            "--window",
            "6s",
            "--budget-bytes",
            "1800",
            path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.len() <= 1800, "exceeded budget: {}", stdout.len());

    // Priority 1 (anchor), Priority 2 (WARN), Priority 3 (out-of-order peer) MUST all be present!
    assert!(
        stdout.contains("ANCHOR_ROOT_CAUSE_BOOM"),
        "anchor missing under tight budget:\n{stdout}"
    );
    assert!(
        stdout.contains("CRITICAL_PRE_WARN_SIGNAL"),
        "WARN missing under tight budget:\n{stdout}"
    );
    assert!(
        stdout.contains("OUT_OF_ORDER_DISPLACED_PEER"),
        "out-of-order displaced peer missing under tight budget:\n{stdout}"
    );

    // Must be emitted in chronological order: WARN (96.5s) < ANCHOR (100.0s) < PEER (100.05s)
    let p_warn = stdout.find("CRITICAL_PRE_WARN_SIGNAL").unwrap();
    let p_anchor = stdout.find("ANCHOR_ROOT_CAUSE_BOOM").unwrap();
    let p_peer = stdout.find("OUT_OF_ORDER_DISPLACED_PEER").unwrap();
    assert!(
        p_warn < p_anchor && p_anchor < p_peer,
        "selected subset not emitted in chronological order:\n{stdout}"
    );
}

#[test]
fn test_value_distribution_summary_header_on_large_q_match_set() {
    let tmp = TempDir::new().unwrap();
    let mut rows = Vec::new();
    let base_ts: i64 = 1_700_000_000_000;
    for i in 0..57 {
        rows.push(serde_json::json!({
            "time": base_ts + i * 1000,
            "ok": false,
            "err": "UnknownHostException",
            "detail": "dns lookup failed for upstream.internal.service"
        }));
    }
    for i in 0..61 {
        rows.push(serde_json::json!({
            "time": base_ts + (60 + i) * 1000,
            "ok": false,
            "err": "ConnectionResetException",
            "detail": "peer reset tcp socket mid-transfer"
        }));
    }
    // Two rare singletons buried at the very end (#119 and #120)!
    rows.push(serde_json::json!({
        "time": base_ts + 200_000,
        "ok": false,
        "err": "DeadlockDetectedException",
        "detail": "tx deadlock on orders"
    }));
    rows.push(serde_json::json!({
        "time": base_ts + 201_000,
        "ok": false,
        "err": "TlsHandshakeExpiredException",
        "detail": "client cert expired"
    }));

    let path = write_file(
        tmp.path(),
        "errors.json",
        serde_json::to_string(&rows).unwrap().as_bytes(),
    );

    let out = bin()
        .args([
            "q",
            "-w",
            "ok=false",
            "--budget-bytes",
            "2048",
            path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.len() <= 2048, "len={}", stdout.len());
    assert!(stdout.starts_with("matches=120\n"), "got:\n{stdout}");

    // Second line must be rare-first summary(err) surfacing BOTH buried singletons!
    let second_line = stdout.lines().nth(1).unwrap_or("");
    assert!(
        second_line.starts_with("summary(err): "),
        "expected summary(err) header right below matches=120:\n{stdout}"
    );
    assert!(
        second_line.contains("DeadlockDetectedException=1(#119)"),
        "rare singleton #119 missing from summary:\n{second_line}"
    );
    assert!(
        second_line.contains("TlsHandshakeExpiredException=1(#120)"),
        "rare singleton #120 missing from summary:\n{second_line}"
    );
    assert!(
        second_line.contains("UnknownHostException=57(#1)"),
        "got:\n{second_line}"
    );
    assert!(
        second_line.contains("ConnectionResetException=61(#58)"),
        "got:\n{second_line}"
    );
    // Rare singletons appear BEFORE the high-count errors
    assert!(
        second_line.find("DeadlockDetectedException").unwrap()
            < second_line.find("UnknownHostException").unwrap(),
        "summary must be sorted rare-first:\n{second_line}"
    );
}

#[test]
fn test_zero_match_proof_with_top_keys_and_nearby_values() {
    let tmp = TempDir::new().unwrap();
    let jsonl = [
        r#"{"time":1700000001000,"status":200,"service":"auth","msg":"ok"}"#,
        r#"{"time":1700000005000,"status":200,"service":"billing","msg":"ok"}"#,
        r#"{"time":1700000010000,"status":404,"service":"auth","msg":"not found"}"#,
    ]
    .join("\n");
    let path = write_file(tmp.path(), "api.jsonl", jsonl.as_bytes());

    // Case 1: valid key, non-matching value -> shows top actual values for `status`
    let out1 = bin()
        .args(["q", "-w", "status=503", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out1.status.success());
    let s1 = String::from_utf8(out1.stdout).unwrap();
    assert!(
        s1.contains("matches=0 scanned=3 records (1 streams, span="),
        "missing zero-match proof header:\n{s1}"
    );
    assert!(s1.contains("top_keys:"), "missing top_keys:\n{s1}");
    assert!(
        s1.contains("nearby_values(status): 200(2), 404(1)"),
        "missing nearby_values:\n{s1}"
    );

    // Case 2: typo in key name (`stat=200` instead of `status=200`) -> suggests closest key `status`
    let out2 = bin()
        .args(["q", "-w", "stat=200", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out2.status.success());
    let s2 = String::from_utf8(out2.stdout).unwrap();
    assert!(
        s2.contains("nearby_values(stat): <key not found; closest keys: status"),
        "expected closest key suggestion for typo:\n{s2}"
    );

    // Case 3: `--json` zero-match proof returns valid JSON with proof fields
    let out3 = bin()
        .args(["q", "--json", "-w", "status=503", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out3.status.success());
    let v3: Value = serde_json::from_slice(&out3.stdout).unwrap();
    assert_eq!(v3["matches"].as_u64(), Some(0));
    assert_eq!(v3["scanned_records"].as_u64(), Some(3));
    assert!(v3["top_keys"].as_array().unwrap().len() >= 3);
    assert!(v3["nearby_values"]["status"].as_array().unwrap().len() == 2);
}

#[test]
fn test_match_centered_excerpt_on_long_single_line_markdown() {
    let tmp = TempDir::new().unwrap();
    // Build a ~5 KB single-line Markdown table row with UTF-8 Thai + emoji around the match at ~3 KB
    let left_pad = "คอลัมน์ข้อมูลยาวมาก_padding_text_for_markdown_table_row_".repeat(35);
    let right_pad = "_tail_content_ภาษาไทย_after_target_marker_🚀_".repeat(35);
    let long_row = format!(
        "| ID-01 | {left_pad} | BEFORE_CTX_123 TARGET_BATTERY_FAULT AFTER_CTX_456 | {right_pad} |"
    );
    assert!(long_row.len() > 4500, "row len={}", long_row.len());
    let md = format!("# Status\n{long_row}\n");
    let path = write_file(tmp.path(), "STATUS.md", md.as_bytes());

    // Default (no `--full`): extracts UTF-8-safe match-centered excerpt +/-120 chars around match!
    let out = bin()
        .args(["q", "TARGET_BATTERY_FAULT", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).expect("must be valid UTF-8");
    assert!(
        stdout.contains("BEFORE_CTX_123 TARGET_BATTERY_FAULT AFTER_CTX_456"),
        "match-centered excerpt missing target & surrounding context:\n{stdout}"
    );
    assert!(
        stdout.contains("...") && stdout.contains("<total "),
        "expected ellipsis and <total NNNNB> marker:\n{stdout}"
    );
    // Compact: much smaller than the 5 KB line!
    assert!(
        stdout.len() < 800,
        "excerpt should be compact (~300-600B), got {}B:\n{stdout}",
        stdout.len()
    );

    // With `--full`: prints full 5 KB line without excerpting
    let full = bin()
        .args([
            "q",
            "--full",
            "TARGET_BATTERY_FAULT",
            path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(full.status.success());
    let full_str = String::from_utf8(full.stdout).unwrap();
    assert!(full_str.len() >= long_row.len());
    assert!(!full_str.contains("<total "));
}

#[test]
fn test_json_matched_oversized_string_shows_excerpt_instead_of_shrinking() {
    let tmp = TempDir::new().unwrap();
    let long_msg = format!(
        "jv on 0|app.maps|1|null|10060|8|2|21:ทางคู่ขนาน ถนนบางนา-ตราด {}",
        "รายละเอียดเส้นทางเพิ่มเติม ".repeat(8)
    );
    assert!(long_msg.len() > 160);
    let fat_b64 = "A".repeat(2000);
    let line = serde_json::json!({
        "time": 1798167717221_i64,
        "event": "map",
        "msg": long_msg,
        "b64": fat_b64,
    })
    .to_string();
    let path = write_file(tmp.path(), "events.jsonl", format!("{line}\n").as_bytes());

    let out = bin()
        .args(["q", "jv (on|off)", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).expect("valid UTF-8");
    // Matched oversized field shows excerpt with the match (NEVER `<msg NNB>`)
    assert!(
        stdout.contains("jv on 0|app.maps") && !stdout.contains("<msg "),
        "matched JSON string field should show excerpt instead of <msg NNB>:\n{stdout}"
    );
    // Unmatched fat field STILL shrinks cleanly!
    assert!(
        stdout.contains("<b64 2000B>"),
        "unmatched fat field must stay shrunk:\n{stdout}"
    );
}
