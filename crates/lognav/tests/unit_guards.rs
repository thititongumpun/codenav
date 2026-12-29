use flate2::write::GzEncoder;
use flate2::Compression;
use lognav::detect::{detect_format, is_binary_path, sniff_is_binary};
use lognav::model::{DisplayRoot, Format, ParsedHandle};
use lognav::signal::normalize_signature;
use lognav::timestamp::{
    extract_text_timestamp, normalize_epoch_int, parse_timestamp_str, parse_window, TsKind,
    WindowSpec,
};
use serde_json::Value;
use std::fs::{self, File};
use std::io::Write;
use std::process::{Command, Stdio};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_lognav"))
}

#[test]
fn test_detect_format_and_binary_guards() {
    assert_eq!(detect_format(b"[INFO] booting up\n"), Format::Text);
    assert_eq!(detect_format(b"[2026-11-21] started\n"), Format::Text);
    assert_eq!(detect_format(b"[main] ready\n"), Format::Text);
    assert_eq!(detect_format(b"[]"), Format::JsonArray);
    assert_eq!(detect_format(b"  \n [ {\"a\": 1} ]"), Format::JsonArray);
    assert_eq!(detect_format(b"\xef\xbb\xbf[{\"a\":1}]"), Format::JsonArray);
    assert_eq!(detect_format(b"{\"a\":1}\n{\"a\":2}\n"), Format::Jsonl);
    assert_eq!(
        detect_format(b"12-27 10:11:12.345  1234  5678 I Tag: hello\n"),
        Format::Logcat
    );

    assert!(is_binary_path("base.apk"));
    assert!(is_binary_path("split.apk.3of5"));
    assert!(is_binary_path("dir/image.PNG"));
    assert!(is_binary_path("classes.dex"));
    assert!(is_binary_path("tiles.pmtiles"));
    assert!(!is_binary_path("notif-123.jsonl"));
    assert!(!is_binary_path("rows.json"));

    assert!(sniff_is_binary(b"abc\x00def", "unknown.dat"));
    assert!(!sniff_is_binary(
        b"{\"ok\":true}\n\x00\x00",
        "corrupt.jsonl"
    ));
}

#[test]
fn test_timestamp_and_handle_and_window_parsers() {
    // s / ms / us / ns normalization
    assert_eq!(normalize_epoch_int(1_700_000_000), Some(1_700_000_000_000));
    assert_eq!(
        normalize_epoch_int(1_700_000_000_123),
        Some(1_700_000_000_123)
    );
    assert_eq!(
        normalize_epoch_int(1_700_000_000_123_456),
        Some(1_700_000_000_123)
    );
    assert_eq!(
        normalize_epoch_int(1_700_000_000_123_456_789),
        Some(1_700_000_000_123)
    );

    // ISO-8601 with Z and offset
    let (z_ms, z_yr) = parse_timestamp_str("2026-12-27T08:00:00.500Z").unwrap();
    let (off_ms, _) = parse_timestamp_str("2026-12-27T15:00:00.500+07:00").unwrap();
    assert_eq!(z_yr, TsKind::Zoned);
    assert_eq!(z_ms, off_ms);

    // Handle parsing with colons in archive name
    let h = ParsedHandle::parse("logs/2026-11-21T09:19:54.zip!sub/a.jsonl:42").unwrap();
    assert_eq!(h.stream, "logs/2026-11-21T09:19:54.zip!sub/a.jsonl");
    assert_eq!(h.sep, ':');
    assert_eq!(h.index, 42);

    let h2 = ParsedHandle::parse("rows.json#9660").unwrap();
    assert_eq!(h2.stream, "rows.json");
    assert_eq!(h2.sep, '#');
    assert_eq!(h2.index, 9660);
    assert!(ParsedHandle::parse("rows.json#0").is_none());

    assert_eq!(parse_window("5s").unwrap(), WindowSpec::TimeMs(5_000));
    assert_eq!(parse_window("250ms").unwrap(), WindowSpec::TimeMs(250));
    assert_eq!(parse_window("2m").unwrap(), WindowSpec::TimeMs(120_000));
    assert_eq!(parse_window("15r").unwrap(), WindowSpec::Rows(15));
}

#[test]
fn test_compression_ratio_bomb_guard_reports_partial() {
    let tmp = TempDir::new().unwrap();
    // Create a highly compressible 3 MiB repeating-space payload (~1000x ratio!) inside a .gz
    let payload = " ".repeat(3 * 1024 * 1024);
    let mut enc = GzEncoder::new(Vec::new(), Compression::best());
    enc.write_all(b"INFO - start\n").unwrap();
    enc.write_all(payload.as_bytes()).unwrap();
    let gz_bytes = enc.finish().unwrap();
    // Verify compressed size is small enough to exceed 200x after 1 MiB
    assert!(gz_bytes.len() < 8_000, "gz_bytes={}", gz_bytes.len());

    let gz_path = tmp.path().join("bomb.log.gz");
    fs::write(&gz_path, &gz_bytes).unwrap();

    let out = bin()
        .args(["map", "--json", gz_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        v["skipped"]["partial"].as_u64().unwrap_or(0) >= 1,
        "expected partial guard hit: {v}"
    );

    // Same bomb inside a zip archive -> caught from central directory before inflating!
    let zip_path = tmp.path().join("bomb.zip");
    {
        let f = File::create(&zip_path).unwrap();
        let mut zw = ZipWriter::new(f);
        let opts =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        zw.start_file("huge.log", opts).unwrap();
        zw.write_all(payload.as_bytes()).unwrap();
        zw.finish().unwrap();
    }
    let zout = bin()
        .args(["map", "--json", zip_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(zout.status.success());
    let zv: Value = serde_json::from_slice(&zout.stdout).unwrap();
    assert!(
        zv["skipped"]["partial"].as_u64().unwrap_or(0) >= 1,
        "expected zip bomb partial: {zv}"
    );
}

#[test]
fn test_stdin_and_fields_and_since_until_and_show_around() {
    let tmp = TempDir::new().unwrap();
    let data = concat!(
        r#"{"time":1700000001000,"svc":"api","code":200,"extra":"x"}"#,
        "\n",
        r#"{"time":1700000005000,"svc":"api","code":503,"extra":"y"}"#,
        "\n",
        r#"{"time":1700000010000,"svc":"db","code":200,"extra":"z"}"#,
        "\n"
    );
    let path = tmp.path().join("svc.jsonl");
    fs::write(&path, data).unwrap();

    // Stdin `-` support
    let mut child = bin()
        .args(["q", "--count", "-w", "code>=500", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(data.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8(out.stdout).unwrap().contains("matches=1"));

    // `--since`, `--until`, `--fields`
    let q = bin()
        .args([
            "q",
            "--since",
            "1700000002000",
            "--until",
            "1700000009000",
            "--fields",
            "svc,code",
            "--json",
            path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(q.status.success());
    let qv: Value = serde_json::from_slice(&q.stdout).unwrap();
    assert_eq!(qv["matches"].as_u64(), Some(1));
    assert_eq!(qv["records"][0]["record"]["svc"].as_str(), Some("api"));
    assert!(qv["records"][0]["record"].get("extra").is_none());

    // `show --around 1`
    let h = format!("{}:2", path.to_str().unwrap());
    let sh = bin()
        .args(["show", &h, "--around", "1", "--json"])
        .output()
        .unwrap();
    assert!(sh.status.success());
    let shv: Value = serde_json::from_slice(&sh.stdout).unwrap();
    assert_eq!(shv["records"].as_array().unwrap().len(), 3);
    assert_eq!(shv["records"][1]["target"].as_bool(), Some(true));
}

#[test]
fn test_ipv6_masking_vs_code_locations_and_compose_signatures_and_timestamps() {
    // 1. Rust panic `file.rs:142:9:` and Java/Python `:line:col:` MUST NOT become `<ipv6>`
    let rust_sig = normalize_signature(
        "thread 'tokio-worker' panicked at src/handler.rs:142:9: unwrap failed",
    );
    assert!(
        !rust_sig.contains("<ipv6>"),
        "Rust panic location wrongly masked as <ipv6>: {rust_sig}"
    );
    assert!(rust_sig.contains("src/handler.rs:"), "sig={rust_sig}");

    let java_sig = normalize_signature("at com.acme.App.run(App.java:42:12:)");
    assert!(
        !java_sig.contains("<ipv6>"),
        "Java location wrongly masked as <ipv6>: {java_sig}"
    );

    let time_sig = normalize_signature("connection timed out at 10:20:30 retrying");
    assert!(
        !time_sig.contains("<ipv6>"),
        "HH:MM:SS wrongly masked as <ipv6>: {time_sig}"
    );

    // Real IPv6 addresses MUST still be masked to `<ipv6>`
    let v6_full = normalize_signature("connect failed to 2001:0db8:85a3:0000:0000:8a2e:0370:7334");
    assert!(
        v6_full.contains("<ipv6>"),
        "full ipv6 not masked: {v6_full}"
    );
    let v6_comp = normalize_signature("bind failed on fe80::1 and ::1");
    assert_eq!(
        v6_comp.matches("<ipv6>").count(),
        2,
        "compressed ipv6 not masked: {v6_comp}"
    );

    // 2. Docker Compose / Java / Spring signatures preserve service tag + full exception class
    let oom = normalize_signature(
        "api-1  | 2026-12-29T10:18:28.640Z ERROR 1 --- [http-nio-8080-exec-42] com.acme.billing.PaymentController - java.lang.OutOfMemoryError: Metaspace",
    );
    assert_eq!(oom, "api-1 java.lang.OutOfMemoryError: Metaspace");

    let psql = normalize_signature(
        "api-1 | 2026-12-29T10:18:29.120Z ERROR [http-nio-8080-exec-7] com.acme.db.PoolManager - org.postgresql.util.PSQLException: FATAL: remaining connection slots are reserved",
    );
    assert!(
        psql.contains("api-1 org.postgresql.util.PSQLException: FATAL: remaining connection slots"),
        "psql signature truncated or mangled: {psql}"
    );

    // 3. Embedded ISO-8601 timestamps in first 96 chars (Docker Compose, Kubernetes, Spring)
    let (ts1, hy1) =
        extract_text_timestamp("api-1  | 2026-12-29T10:18:28.640Z ERROR [main] app - boom")
            .expect("should parse Docker Compose ISO-8601 timestamp");
    assert_eq!(hy1, TsKind::Zoned);
    let (expected_ms, _) = parse_timestamp_str("2026-12-29T10:18:28.640Z").unwrap();
    assert_eq!(ts1, expected_ms);

    let (ts2, hy2) =
        extract_text_timestamp("[pod/worker-abc123] 2026-12-29 17:18:28.640+07:00 WARN retrying")
            .expect("should parse k8s ISO-8601 timestamp with offset");
    assert_eq!(hy2, TsKind::Zoned);
    assert_eq!(ts2, expected_ms);

    // Multi-byte UTF-8 Thai text straddling byte 64 must never panic
    assert_eq!(
        extract_text_timestamp(
            "| The city's road map for the public one App too: switch แผนที่ → แผนที่ Google |",
        ),
        None
    );

    // 4. DisplayRoot relative handle formatting
    let dir_tmp = TempDir::new().unwrap();
    let sub = dir_tmp.path().join("l1227");
    fs::create_dir_all(&sub).unwrap();
    let file_path = sub.join("rows.json");
    fs::write(&file_path, "[]").unwrap();

    let root_dir = DisplayRoot::from_paths(&[dir_tmp.path().to_string_lossy().into_owned()]);
    assert_eq!(
        root_dir.format_handle(&file_path.to_string_lossy(), '#', 9660),
        "l1227/rows.json#9660"
    );

    let root_file = DisplayRoot::from_paths(&[file_path.to_string_lossy().into_owned()]);
    assert_eq!(
        root_file.format_handle(&file_path.to_string_lossy(), '#', 9660),
        "rows.json#9660"
    );
}
