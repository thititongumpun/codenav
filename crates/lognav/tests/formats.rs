//! One small file per log format or mix of formats: does lognav read level, time and message the
//! way a person would, and do its own handles work?

use serde_json::Value;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use tempfile::TempDir;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_lognav"))
}

/// Run in `dir` and return stdout; the exit code must be 0.
fn run(dir: &Path, args: &[&str]) -> String {
    let out = bin().current_dir(dir).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn count(content: &[u8], args: &[&str]) -> u64 {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.log"), content).unwrap();
    let mut full = vec!["q", "--count", "--json"];
    full.extend(args);
    full.push("a.log");
    let v: Value = serde_json::from_str(&run(tmp.path(), &full)).unwrap();
    v["matches"].as_u64().unwrap()
}

fn map_json(content: &str) -> Value {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.log"), content).unwrap();
    serde_json::from_str(&run(tmp.path(), &["map", "--json", "a.log"])).unwrap()
}

#[test]
fn levels_are_found_in_common_formats() {
    let errors = [
        // JSON loggers
        r#"{"level":50,"msg":"charge refused"}"#,
        r#"{"level":60,"msg":"cannot bind"}"#,
        r#"{"levelname":"ERROR","message":"x"}"#,
        r#"{"log.level":"error","message":"x"}"#,
        r#"{"log":{"level":"error"},"message":"x"}"#,
        r#"{"@l":"Error","@mt":"x"}"#,
        r#"{"Level":"Error","MessageTemplate":"x"}"#,
        r#"{"severity":"EMERGENCY","message":"x"}"#,
        r#"{"PRIORITY":"3","MESSAGE":"x"}"#,
        r#"{"version":"1.1","short_message":"x","level":3}"#,
        r#"{"t":{"$date":"2026-12-29T17:00:00.000+07:00"},"s":"E","c":"NETWORK","msg":"x"}"#,
        r#"{"status":"500","uri":"/pay"}"#,
        r#"{"level":"info","res":{"statusCode":500},"msg":"request completed"}"#,
        // The application's own line behind a transport prefix
        r#"{"log":"ERROR charge refused\n","stream":"stderr","time":"2026-12-29T17:00:00Z"}"#,
        r#"{"log":"{\"level\":\"error\",\"msg\":\"charge refused\"}\n","stream":"stderr"}"#,
        r#"2026-12-29T17:00:00.1Z stdout F {"level":"error","msg":"charge refused"}"#,
        r#"2026-12-29T17:00:00.1Z stderr F error: charge refused"#,
        r#"api-1  | {"level":"error","msg":"charge refused"}"#,
        r#"[pod/api-7d9f/api] {"level":"error","msg":"charge refused"}"#,
        // logfmt
        r#"time=2026-12-29T17:00:00.000+07:00 level=ERROR msg="charge refused" id=1"#,
        r#"ts=1798538400.123 caller=main.go:12 level=error msg="charge refused""#,
        r#"at=error code=H12 desc="Request timeout" method=GET path="/" status=503"#,
        // Build tools and CI
        "2026-12-29T17:00:00.1Z ##[error]Process completed with exit code 1.",
        "npm error code ERESOLVE",
        "npm ERR! code ELIFECYCLE",
        "src/app.ts(4,2): error TS2304: Cannot find name x.",
        "main.c:4:9: error: expected ';' before '}' token",
        "FAIL src/pay.test.js",
        // Text loggers
        "2026-12-29T17:00:00.1Z\terror\tapi/h.go:42\tcharge refused",
        "ERRO[0002] charge refused",
        "E1229 17:00:00.123456       1 a.go:70] charge refused",
        "2026-12-29 17:00:00,123 - pay - ERROR - charge refused",
        "2026-12-29 17:00:00.123 | ERROR    | pay:run:12 - charge refused",
        "[2026-12-29 17:00:00,123: ERROR/MainProcess] charge refused",
        "[2026-12-29 17:00:00] production.ERROR: charge refused",
        "E, [2026-12-29T17:00:00.123456 #1234] ERROR -- : charge refused",
        "fail: Shop.Pay[0]",
        // Servers
        "2026/12/29 17:00:00 [crit] 31#31: open() x (13: Permission denied)",
        "[Tue Dec 29 17:00:00.123456 2026] [core:error] [pid 1] x",
        "2026-12-29 17:00:00.123 UTC [77] ERROR:  relation does not exist",
        "Dec 29 17:00:00 host-a sshd[9]: error: connection closed",
        "<11>1 2026-12-29T17:00:00.003Z host-a svc 77 ID1 - disk write lost",
        r#"203.0.113.9 - - [29/Dec/2026:17:00:01 +0700] "GET /pay HTTP/1.1" 500 5"#,
        "[GIN] GET /pay 502 12ms",
        // Runtimes
        "Uncaught Error: Cannot find module pay",
        "Exception in thread \"main\" java.lang.Exception: boom",
        "panic: runtime error: index out of range [3] with length 2",
    ];
    for line in errors {
        assert_eq!(count(line.as_bytes(), &["--min-level", "E"]), 1, "{line}");
    }
    let warnings = [
        r#"{"level":40,"msg":"slow"}"#,
        r#"time=2026-12-29T17:00:00Z level=WARN msg="retry failed" err="timeout""#,
        "2026-12-29 17:00:00,123 - pay - WARNING - slow",
        "17:00:00.123 [main] WARN  com.shop.Pay - slow",
        "[2026-12-29 17:00:00 +0700] [7] [WARNING] Worker with pid 9 was slow",
        "2026-12-29 17:00:00.123 UTC [77] WARNING:  slow",
        "2026-12-29T17:00:00.1Z 9 [Warning] [MY-010055] [Server] slow",
        "2026-12-29T17:00:00.1Z stdout F WARN slow charge",
        "npm warn deprecated x@1.0.0",
    ];
    for line in warnings {
        assert_eq!(count(line.as_bytes(), &["--min-level", "W"]), 1, "{line}");
        assert_eq!(count(line.as_bytes(), &["--min-level", "E"]), 0, "{line}");
    }
}

#[test]
fn healthy_lines_are_not_errors() {
    let healthy = [
        "2026-12-29T17:00:00Z INFO registered ValidationError handler",
        "2026-12-29T17:00:01Z DEBUG mapping NotFoundException to 404",
        "2026-12-29T17:00:02Z INFO 3 jobs in FAILED state were cleaned",
        "--- PASS: TestError (0.00s)",
        "=== RUN   TestError",
        r#"{"level":"info","stack":"prod-eu","msg":"ok"}"#,
        r#"{"level":30,"msg":"ok"}"#,
        r#"203.0.113.9 - - [29/Dec/2026:17:00:00 +0700] "GET /ErrorBoundaryError.js HTTP/1.1" 200 5"#,
        "I think the error page looks fine",
        "Notice the alert colours in the design",
    ];
    for line in healthy {
        assert_eq!(count(line.as_bytes(), &["--min-level", "W"]), 0, "{line}");
    }
}

#[test]
fn time_formats_and_offsets_are_read_as_the_same_instant() {
    // All of these are 10:00:00 UTC
    let zoned = [
        "2026-12-29T17:00:00+07:00 x",
        "[2026-12-29 17:00:00 +0700] [7] x",
        "2026-12-29 17:00:00.000 +07 [12] LOG:  x",
        "2026-12-29 10:00:00.000 UTC [12] LOG:  x",
        r#"203.0.113.9 - alice [29/Dec/2026:17:00:00 +0700] "GET / HTTP/1.1" 200 5"#,
        r#"level=info ts=2026-12-29T10:00:00Z msg=x"#,
        "api-1  | 2026-12-29T10:00:00Z x",
        "INFO [main] 2026-12-29T10:00:00Z x",
        "<14>1 2026-12-29T10:00:00Z host-a svc 77 ID1 - x",
    ];
    for line in zoned {
        let args = [
            "--since",
            "2026-12-29T09:59:59Z",
            "--until",
            "2026-12-29T17:00:01+07:00",
        ];
        assert_eq!(count(line.as_bytes(), &args), 1, "{line}");
    }
    // No offset or no year: compared with the clock as written
    let local = [
        "2026/12/29 17:00:00 x",
        "2026-12-29 17:00:00,123 x",
        "Dec 29 17:00:00 host-a svc[1]: x",
        "E1229 17:00:00.123456 1 a.go:70] x",
        "[Tue Dec 29 17:00:00.123456 2026] [core:error] x",
        "7:M 29 Dec 2026 17:00:00.123 # x",
        "[29-Dec-2026 17:00:00] PHP Notice: x",
        "12-29 17:00:00.000   100   101 E Pay: x",
    ];
    for line in local {
        let args = [
            "--since",
            "2026-12-29T16:59:59",
            "--until",
            "2026-12-29T17:00:01",
        ];
        assert_eq!(count(line.as_bytes(), &args), 1, "{line}");
        assert_eq!(
            count(line.as_bytes(), &["--since", "2026-12-29T17:00:01"]),
            0,
            "{line}"
        );
    }
    // A year-less bound works on dated logs
    let base = "2026-12-29T17:00:10Z a\n2026-12-29T17:00:20Z b\n2026-12-29T17:00:30Z c\n";
    assert_eq!(count(base.as_bytes(), &["--since", "12-29 17:00:20"]), 2);
    assert_eq!(count(base.as_bytes(), &["--until", "12-29 17:00:20"]), 2);
}

#[test]
fn times_inside_the_message_and_without_offset_do_not_fake_time_jumps() {
    let v = map_json(
        "2026-12-29T10:00:00Z INFO start\n\
         next run is planned for 2026-12-30 09:00:00\n\
         2026-12-29T17:00:01+07:00 INFO same second in another zone\n\
         2026/12/29 17:00:02 worker started\n\
         2026-12-29T10:00:03Z INFO end\n",
    );
    assert_eq!(v["time_health"]["reversals"], 0, "{v}");
    assert_eq!(v["time_health"]["gaps_count"], 0, "{v}");
    assert_eq!(v["time_span"]["end"], "2026-12-29T10:00:03.000Z", "{v}");
    assert_eq!(v["other_time_spans"][0]["records"], 1, "{v}");
    // A local time is never printed as UTC
    assert_eq!(
        v["other_time_spans"][0]["start"], "2026-12-29T17:00:02.000",
        "{v}"
    );
}

#[test]
fn missing_time_is_reported_or_taken_from_the_record_before() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.log"), "plain one\nplain two\n").unwrap();
    let out = run(
        tmp.path(),
        &["q", "--count", "--since", "2026-12-29T00:00:00Z", "a.log"],
    );
    assert!(out.contains("2 records have no readable time"), "{out}");

    let go = "2026-12-29T17:00:00Z INFO ok\npanic: runtime error: index out of range\n";
    let args = ["--since", "2026-12-29T16:00:00Z", "--min-level", "E"];
    assert_eq!(count(go.as_bytes(), &args), 1);
}

#[test]
fn logfmt_records_group_by_level_and_message() {
    let users = ["ann", "bob", "cat", "dan", "eve", "fay"];
    let mut log = String::new();
    for i in 0..60 {
        let user = users[i % 6];
        log.push_str(&format!(
            "time=2026-12-29T17:00:{i:02}.000+07:00 level=INFO msg=\"order seen\" id=10{i}_99{i} note=\"hi {user}\"\n"
        ));
        if i % 2 == 0 {
            log.push_str(&format!(
                "time=2026-12-29T17:00:{i:02}.500+07:00 level=WARN msg=\"reply failed\" order=77{i}_12{i} user={user}\n"
            ));
        }
    }
    log.push_str("time=2026-12-29T17:01:00.000+07:00 level=ERROR msg=\"store down\" err=\"connect refused\"\n");
    let v = map_json(&log);
    let sigs = v["signals"].as_array().unwrap();
    assert_eq!(sigs.len(), 2, "{v}");
    assert_eq!(sigs[0]["level"], "ERROR", "{v}");
    assert!(
        sigs[0]["signature"]
            .as_str()
            .unwrap()
            .contains("connect refused"),
        "{v}"
    );
    assert_eq!(
        (&sigs[1]["level"], sigs[1]["count"].as_u64()),
        (&"WARN".into(), Some(30)),
        "{v}"
    );
    // Shapes tell messages apart instead of saying `level=INFO`
    let shapes = v["shapes"].to_string();
    assert!(
        shapes.contains("order seen") && shapes.contains("reply failed"),
        "{shapes}"
    );

    // Fields can be queried as in JSON
    assert_eq!(
        count(log.as_bytes(), &["-w", "level=warn", "-w", "user=ann"]),
        10
    );
}

#[test]
fn attributes_after_a_text_message_do_not_split_clusters() {
    let log: String = ["alpha", "beta", "gamma"]
        .iter()
        .map(|h| format!("2026-12-29T17:00:00Z ERROR connect failed host={h} err=refused\n"))
        .collect();
    let v = map_json(&log);
    assert_eq!(v["signals"].as_array().unwrap().len(), 1, "{v}");
    assert!(
        v["signals"][0]["signature"]
            .as_str()
            .unwrap()
            .contains("err=refused"),
        "{v}"
    );
}

#[test]
fn one_message_with_many_error_texts_is_one_cluster() {
    let mut log = String::new();
    for word in [
        "alpha", "beta", "gamma", "delta", "eta", "iota", "kappa", "mu", "nu", "xi",
    ] {
        let line = format!(
            "{{\"level\":\"error\",\"msg\":\"send failed\",\"err\":\"no route to {word}\"}}\n"
        );
        log.push_str(&line.repeat(if word == "xi" { 1 } else { 3 }));
    }
    let v = map_json(&log);
    let sigs = v["signals"].as_array().unwrap();
    assert_eq!(sigs.len(), 1, "{v}");
    assert_eq!(sigs[0]["count"], 28, "{v}");
    assert!(
        sigs[0]["signature"]
            .as_str()
            .unwrap()
            .contains("no route to xi"),
        "{v}"
    );
}

#[test]
fn most_frequent_problem_stays_near_the_top() {
    let mut log = String::new();
    for w in ["ab", "cd", "ef", "gh", "ij", "kl", "mn", "op"] {
        log.push_str(&format!("ERROR one-off {w}\n"));
    }
    log.push_str(&"WARN queue is slow\n".repeat(40));
    let v = map_json(&log);
    let pos = v["signals"]
        .as_array()
        .unwrap()
        .iter()
        .position(|s| s["count"] == 40);
    assert_eq!(pos, Some(2), "{v}");
}

#[test]
fn json_and_text_lines_in_one_file_are_all_searched() {
    let mixed = "{\"port\":8080,\"env\":\"prod\"}\n\
                 2026-12-29T17:00:01Z INFO ok 1\n\
                 2026-12-29T17:00:09Z ERROR charge refused\n";
    assert_eq!(count(mixed.as_bytes(), &["ERROR"]), 1);
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.log"), mixed).unwrap();
    assert!(run(tmp.path(), &["show", "a.log:3"]).contains("charge refused"));

    let mut jsonl = "{\"level\":\"info\",\"msg\":\"ok\"}\n".repeat(30);
    jsonl.push_str("panic: runtime error: boom\n\ngoroutine 1 [running]:\nmain.main()\n\t/app/main.go:9 +0x1d\n");
    assert_eq!(count(jsonl.as_bytes(), &["panic"]), 1);
    assert_eq!(count(jsonl.as_bytes(), &["--min-level", "E"]), 1);
}

#[test]
fn json_that_is_not_one_object_per_line() {
    let docs = [
        "{\n  \"level\": \"error\",\n  \"msg\": \"charge refused\"\n}\n",
        "{\"level\": \"info\",\n \"msg\": \"a\"}\n{\"level\": \"error\",\n \"msg\": \"b\"}\n",
        r#"{"logs":[{"level":"info","msg":"a"},{"level":"error","msg":"charge refused"}]}"#,
        "{\n  \"count\": 2,\n  \"items\": [\n    {\"level\": \"error\", \"msg\": \"b\"}\n  ]\n}\n",
        "[{\"level\":\"info\",\"msg\":\"a\"}]\n[{\"level\":\"error\",\"msg\":\"charge refused\"}]\n",
    ];
    for doc in docs {
        assert_eq!(count(doc.as_bytes(), &["--min-level", "E"]), 1, "{doc}");
    }
    // A config dump at start-up does not turn the log after it into broken JSON
    let dump = "{\n  \"port\": 8080\n}\n2026-12-29T17:00:01Z ERROR charge refused\n";
    assert_eq!(count(dump.as_bytes(), &["--min-level", "E"]), 1);
}

#[test]
fn utf16_logs_are_decoded() {
    let text = "\u{feff}2026-12-29T17:00:00Z ERROR charge refused 🚫\r\n".repeat(3000);
    let le: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let be: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
    for bytes in [le, be] {
        assert_eq!(count(&bytes, &["charge refused 🚫"]), 3000);
    }
}

#[test]
fn interleaved_logcat_keeps_file_order_and_every_handle() {
    let tmp = TempDir::new().unwrap();
    let mut log = String::from("12-29 17:00:00.000   100   101 E Pay: charge refused\n");
    for i in 1..60 {
        let tid = 200 + i % 4;
        log.push_str(&format!(
            "12-29 17:00:{i:02}.000   200   {tid} I Net: ok {i}\n"
        ));
    }
    fs::write(tmp.path().join("lc.txt"), log).unwrap();
    let v: Value = serde_json::from_str(&run(tmp.path(), &["map", "--json", "lc.txt"])).unwrap();
    assert_eq!(v["time_health"]["reversals"], 0, "{v}");
    for line in 1..=60 {
        run(tmp.path(), &["show", &format!("lc.txt:{line}")]);
    }
    let first = run(tmp.path(), &["q", "--limit", "1", "lc.txt"]);
    assert!(first.contains("lc.txt:1 "), "{first}");
}

/// Every handle that map or q prints must open in `show` and work as `--around`.
#[test]
fn printed_handles_can_be_used_as_they_are() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    fs::create_dir_all(dir.join("logs/api v2")).unwrap();
    let body = "2026-12-29T17:00:00Z INFO ok\n2026-12-29T17:00:01Z ERROR charge refused\n";
    fs::write(dir.join("logs/api.log"), body).unwrap();
    fs::write(
        dir.join("logs/api v2/b.log"),
        body.replace("charge", "refund"),
    )
    .unwrap();
    let mut zip = zip::ZipWriter::new(fs::File::create(dir.join("logs/old.zip")).unwrap());
    zip.start_file("in/c.log", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(body.replace("charge", "archive").as_bytes())
        .unwrap();
    zip.finish().unwrap();

    let abs = dir.join("logs").to_string_lossy().into_owned();
    let abs_file = dir.join("logs/api.log").to_string_lossy().into_owned();
    for (input, as_is) in [
        ("logs/api.log", true),
        ("./logs/api.log", true),
        ("logs", true),
        (".", true),
        (abs.as_str(), false),
        (abs_file.as_str(), false),
    ] {
        let v: Value = serde_json::from_str(&run(dir, &["map", "--json", input])).unwrap();
        let signals = v["signals"].as_array().unwrap();
        assert!(!signals.is_empty(), "{input}: {v}");
        assert_eq!(v.get("handle_root").is_none(), as_is, "{input}: {v}");
        for s in signals {
            let handle = s["first"].as_str().unwrap();
            let shown = if as_is {
                run(dir, &["show", handle])
            } else {
                run(dir, &["show", handle, input])
            };
            assert!(shown.contains("refused"), "{input} {handle}: {shown}");
            let around = run(dir, &["q", "--around", handle, input]);
            assert!(around.contains("refused"), "{input} {handle}: {around}");
        }
        // The NEXT commands run as printed
        let next = v["next"]
            .as_str()
            .unwrap()
            .replace("lognav ", "\"$LOGNAV\" ");
        let sh = Command::new("sh")
            .current_dir(dir)
            .env("LOGNAV", env!("CARGO_BIN_EXE_lognav"))
            .args(["-ec", &next])
            .output()
            .unwrap();
        assert!(
            sh.status.success(),
            "{next}: {}",
            String::from_utf8_lossy(&sh.stderr)
        );
    }

    let miss = bin()
        .args(["show", "api.log:2"])
        .current_dir(dir)
        .output()
        .unwrap();
    assert_eq!(miss.status.code(), Some(2));
    let err = String::from_utf8_lossy(&miss.stderr).into_owned();
    assert!(err.contains("lognav show api.log:2 <that path>"), "{err}");
}

#[test]
fn stdin_handles_work_on_the_same_input() {
    let pipe = |args: &[&str]| {
        let mut child = bin()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"INFO ok\nERROR charge refused\n")
            .unwrap();
        String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap()
    };
    assert!(pipe(&["map", "-"]).contains("@stdin:2"));
    assert!(pipe(&["show", "stdin:2"]).contains("charge refused"));
}

#[test]
fn time_is_printed_once() {
    let tmp = TempDir::new().unwrap();
    let write = |name: &str, body: &str| fs::write(tmp.path().join(name), body).unwrap();
    write("a.log", "2026-12-29T17:00:01Z ERROR charge refused\n");
    write(
        "b.jsonl",
        "{\"time\":\"2026-12-29T17:00:01Z\",\"msg\":\"x\"}\n",
    );
    write("c.jsonl", "{\"time\":1798563601000,\"msg\":\"x\"}\n");
    for name in ["a.log", "b.jsonl", "c.jsonl"] {
        for args in [vec!["q", name], vec!["show", &format!("{name}:1")]] {
            let out = run(tmp.path(), &args);
            assert_eq!(out.matches("17:00:01").count(), 1, "{args:?}: {out}");
        }
    }
    // Projected away: the time is shown in front again
    let out = run(tmp.path(), &["q", "--fields", "msg", "b.jsonl"]);
    assert!(out.contains("17:00:01"), "{out}");
}

#[test]
fn around_accepts_times_as_written_and_row_windows() {
    let tmp = TempDir::new().unwrap();
    let log: String = (0..40)
        .map(|i| format!("2026-12-29T17:00:{i:02}Z INFO step {i}\n"))
        .collect();
    fs::write(tmp.path().join("a.log"), log).unwrap();
    for (at, window, want) in [
        ("2026-12-29T17:00:20", "1s", 3),
        ("2026-12-29 17:00:20", "1s", 3),
        ("2026-12-30T00:00:20+07:00", "1s", 3),
        ("2026-12-29T17:00:20Z", "2r", 5),
    ] {
        let args = ["q", "--json", "--around", at, "--window", window, "a.log"];
        let v: Value = serde_json::from_str(&run(tmp.path(), &args)).unwrap();
        assert_eq!(v["matches"], want, "{at} {window}: {v}");
    }
}

#[test]
fn progress_lines_and_compose_services_stay_separate() {
    let tmp = TempDir::new().unwrap();
    let write = |name: &str, body: &str| fs::write(tmp.path().join(name), body).unwrap();
    write(
        "cr.log",
        "progress 10%\rprogress 100%\rERROR build broke\nINFO done\n",
    );
    assert!(run(tmp.path(), &["show", "cr.log:1"]).contains("build broke"));

    let v = map_json(
        "api-1  | thread main panicked at src/a.rs:4:9:\ndb-1   | ERROR disk write lost\n",
    );
    assert_eq!(v["signals"].as_array().unwrap().len(), 2, "{v}");

    // A stack trace behind a service prefix stays with its error, and any of its lines opens it
    write(
        "c.log",
        "api-1 | ERROR java.lang.IllegalStateException: boom\napi-1 | \tat shop.Pay.run(Pay.java:4)\napi-1 | \tat shop.Main.main(Main.java:9)\napi-1 | INFO ok\n",
    );
    let shown = run(tmp.path(), &["show", "c.log:3"]);
    assert!(
        shown.contains("boom") && shown.contains("Main.java:9"),
        "{shown}"
    );
}

#[test]
fn odd_bytes_near_a_timestamp_do_not_crash() {
    for line in [
        "2026-12-29 17:00:…x",
        "{\"time\":\"2026-12-29T17:00:00-aé:99\",\"msg\":\"x\"}",
        "[2026-12-29 17:00:00é",
        "Dec é9 17:00:00",
        "é=2026",
        "<é>",
        "time=\"é",
        "[é",
    ] {
        assert_eq!(count(line.as_bytes(), &[]), 1, "{line}");
        map_json(line);
    }
}

#[test]
fn where_uses_the_leftmost_operator() {
    let log = b"{\"msg\":\"a=b\"}\n{\"msg\":\"c\"}\n";
    assert_eq!(count(log, &["-w", "msg~a=b"]), 1);
}
