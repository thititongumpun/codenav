//! Logs that once gave a wrong answer: healthy lines read as errors, errors that went missing,
//! records that disappeared, secrets that were printed.

use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn run(dir: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_lognav"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {err}");
    String::from_utf8(out.stdout).unwrap()
}

fn with_log(content: &str) -> TempDir {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.log"), content).unwrap();
    tmp
}

fn on(content: &str, args: &[&str]) -> String {
    let mut full = args.to_vec();
    full.push("a.log");
    run(with_log(content).path(), &full)
}

fn json(content: &str, args: &[&str]) -> Value {
    let mut full = args.to_vec();
    full.push("--json");
    serde_json::from_str(&on(content, &full)).unwrap()
}

/// First letters of the levels of all records, `-` when there is none.
fn levels(content: &str) -> String {
    let v = json(content, &["q", "--full"]);
    let records = v["records"].as_array().unwrap().iter();
    records
        .map(|r| r["level"].as_str().map_or("-", |l| &l[..1]).to_string())
        .collect()
}

fn count(content: &str, args: &[&str]) -> u64 {
    let mut full = vec!["q", "--count"];
    full.extend(args);
    json(content, &full)["matches"].as_u64().unwrap()
}

#[test]
fn level_is_read_from_the_header() {
    for (want, log) in [
        // Python basicConfig, NLog, CSV, gunicorn, log4j with a plain thread name
        ("IWD", "INFO:pay:charge failed once, retried ok\nWARNING:pay:slow\nDEBUG:urllib3.connectionpool:Starting\n"),
        ("IW", "2026-12-29 17:00:00.1234|INFO|Shop.Pay|previous attempt failed\n2026-12-29 17:00:01.1234|WARN|Shop.Pay|slow\n"),
        ("IW", "2026-12-29T17:00:00Z,INFO,pay,previous attempt failed\n2026-12-29T17:00:00Z,WARN,pay,slow\n"),
        ("I", "2026-12-29 17:00:00,123 [gunicorn.error] INFO Booting worker with pid: 9\n"),
        ("IW", "2026-12-29 17:00:00,123 main INFO c.s.Pay - attempt failed\n2026-12-29 17:00:00,123 main WARN c.s.Pay - slow\n"),
        // rsyslog ISO, stern, gh run view --log
        ("IW", "2026-12-29T17:00:00.1+07:00 web app[8]: INFO previous attempt failed\n2026-12-29T17:00:01.1+07:00 web app[8]: WARN slow\n"),
        ("IWE", "api-7d9f-xk2 api 2026-12-29T10:00:00Z INFO attempt failed\napi-7d9f-xk2 api 2026-12-29T10:00:01Z WARN slow\napi-7d9f-xk2 api 2026-12-29T10:00:02Z ERROR refused\n"),
        ("-E", "build\tRun all the unit tests\t2026-12-29T10:00:01.1Z ok\nbuild\tRun all the unit tests\t2026-12-29T10:00:02.1Z ##[error]Process completed with exit code 1.\n"),
        // logcat -v time / -v tag, iOS, Windows CBS
        ("EI", "12-29 17:00:00.000 E/Pay     ( 1234): charge refused\n12-29 17:00:00.200 I/Pay     ( 1234): previous attempt failed\n"),
        ("EI", "E/Pay     : charge refused\nI/Pay     : previous attempt failed\n"),
        ("EI", "Dec 29 17:00:00 phone App[123] <Error>: charge refused\nDec 29 17:00:00 phone App[123] <Notice>: attempt failed\n"),
        ("IE", "2026-12-29 17:00:00, Info                  CBS    Failed to find package\n2026-12-29 17:00:01, Error                 CBS    Cannot open store\n"),
        // Terraform, tsc --pretty, eslint, apt, kotlinc, yarn, pnpm
        ("-E---", "╷\n│ Error: Invalid provider configuration\n│ \n│   on main.tf line 3\n╵\n"),
        ("E", "src/app.ts:4:2 - error TS2304: Cannot find name 'x'.\n"),
        ("-E", "/app/src/a.js\n  12:5  error    'x' is not defined  no-undef\n"),
        ("EE", "E: Unable to locate package x\ne: file:///app/A.kt:4:1 Unresolved reference: foo\n"),
        ("E", "error Command failed with exit code 1.\n"),
        ("E", " ERR_PNPM_FETCH_404  GET https://registry.example/x: Not Found - 404\n"),
        // The logger's level is not the attribute called level
        ("EEEE", "2026-12-29T17:00:00Z ERROR checkout failed at=cart user=1 order=2 sku=3\n2026-12-29T17:00:01Z ERROR player died level=3 hp=0 zone=a id=9\n2026-12-29T17:00:02Z ERROR battery fault level=30 hp=0 zone=a id=9\n2026-12-29T17:00:03Z ERROR request failed msg=\"bad gateway\" t=30ms\n"),
        ("W", "2026-12-29T17:00:00Z WARN retry failed at=cart user=1 order=2 sku=3\n"),
        // JSON: level inside the message, OpenTelemetry, Datadog, load balancer
        ("IEW", "{\"timestamp\":1798538400000,\"message\":\"INFO previous attempt failed\"}\n{\"timestamp\":1798538400000,\"message\":\"{\\\"level\\\":\\\"error\\\",\\\"msg\\\":\\\"refused\\\"}\"}\n{\"timestamp\":1798538400000,\"message\":\"WARN slow\"}\n"),
        ("EE", "{\"SeverityText\":\"ERROR\",\"SeverityNumber\":17,\"Body\":\"refused\"}\n{\"severityNumber\":17,\"body\":\"refused\"}\n"),
        ("EI", "{\"status\":\"error\",\"message\":\"refused\"}\n{\"status\":\"info\",\"message\":\"attempt failed\"}\n"),
        ("E-", "{\"elb_status_code\":502,\"request_url\":\"/pay\"}\n{\"elb_status_code\":200,\"request_url\":\"/pay\"}\n"),
        ("EE", "{\"log\":\"started worker\",\"error\":\"disk full\"}\n{\"log\":\"/var/log/app.log\",\"ok\":false}\n"),
        // Crashes without a level
        ("F", "fatal error: concurrent map writes\n\ngoroutine 12 [running]:\nmain.run(0x1)\n\t/app/main.go:12 +0x1d\n"),
        ("FE", "Dec 29 17:00:00 web kernel: [12345.678901] Out of memory: Killed process 1234 (java)\nDec 29 17:00:01 web kernel: [12346.1] blk_update_request: I/O error, dev sda, sector 2048\n"),
        ("F", "[29-Dec-2026 17:00:00 UTC] PHP Fatal error:  Allowed memory size exhausted in /app/a.php on line 12\n"),
        ("E", "I, [2026-12-29T17:00:00.223456 #12]  INFO -- : [3fa2] Completed 500 Internal Server Error in 12ms\n"),
        // One line per number in brackets is not JSON
        ("-EF", "[    0.000000] Linux version 6.12.0\n[   12.300000] EXT4-fs: I/O error on sda1\n[   14.300000] Out of memory: Killed process 1234 (java)\n"),
        ("IE", "[1] 2026/12/29 17:00:00 [INF] start\n[1] 2026/12/29 17:00:01 [ERR] refused\n"),
        ("-E", "[0] vite ready\n[1] Error: connect ECONNREFUSED\n"),
        // A worse line of the same thread is not part of the one before it
        ("IFI", "12-29 10:00:00.000  100  100 I Net: request start\n12-29 10:00:00.001  100  100 F Net:   native crash dump follows\n12-29 10:00:00.002  100  100 I Net: next\n"),
    ] {
        assert_eq!(levels(log), want, "{log}");
    }
}

#[test]
fn clean_runs_have_no_signals() {
    for log in [
        "Build succeeded.\n    0 Warning(s)\n    0 Error(s)\n",
        "# TOTAL: 12\n# PASS:  12\n# FAIL:  0\n# ERROR: 0\n",
        "Total: 0 (UNKNOWN: 0, LOW: 0, MEDIUM: 0, HIGH: 0, CRITICAL: 0)\n",
        "tests/test_api.py::TestValidationError::test_ok PASSED [ 50%]\n",
        "ok 1 - throws TypeError on null\n# pass 1\n# fail 0\n",
        "100% tests passed, 0 tests failed out of 12\n",
        "2026-12-29T17:00:00.123Z   fail-on-cache-miss: false\n2026-12-29T17:00:01.123Z HEAD is now at 3fa21bc Fix ValueError when cart is empty\n",
        "2026-12-29 10:00:00.000 UTC [77] LOG:  statement: SELECT * FROM jobs WHERE status = 'FAILED'\n",
        "  Job Load (0.3ms)  SELECT * FROM jobs WHERE status IN ('FAILED')\n",
        "2026-12-29T17:00:00Z done ok=true failed=false\n",
        "    restart: on-failure\n",
        "Failed requests:        0\n",
        "2026-12-29T17:00:00.123+0700\t120 document(s) restored successfully. 0 document(s) failed to restore.\n",
    ] {
        let v = json(log, &["map"]);
        assert_eq!(v["signals"].as_array().map(Vec::len), Some(0), "{log}{v}");
    }
}

#[test]
fn real_failures_next_to_zero_words_still_count() {
    for log in [
        "job returned 0 but failed to upload\n",
        "3 tests failed, 0 skipped\n",
        "Failed requests:        7\n",
        "# FAIL:  3\n",
        "error=timeout failed=true\n",
    ] {
        assert_eq!(count(log, &["--min-level", "E"]), 1, "{log}");
    }
}

#[test]
fn json_object_with_a_list_is_kept_when_it_is_the_record() {
    let one = "{\"level\":\"error\",\"msg\":\"charge failed\",\"items\":[{\"sku\":\"a\"},{\"sku\":\"b\"}]}\n";
    let pretty = "{\n \"level\":\"error\",\n \"msg\":\"charge failed\",\n \"items\":[{\"sku\":\"a\"}]\n}\n{\n \"level\":\"info\",\n \"msg\":\"ok\"\n}\n";
    let body = "{\n  \"status\": 500,\n  \"error\": \"charge failed\",\n  \"data\": [\n    {\"id\": 1}\n  ]\n}\n";
    for log in [one, pretty, body] {
        assert_eq!(count(log, &["charge failed"]), 1, "{log}");
        assert_eq!(count(log, &["--min-level", "E"]), 1, "{log}");
    }
    // A real wrapper is opened, and nothing next to the list is lost
    let wrapper = "{\"nextToken\":\"abc-1\",\"logs\":[{\"level\":\"info\",\"msg\":\"a\"},{\"level\":\"error\",\"msg\":\"b\"}]}";
    assert_eq!(count(wrapper, &["--min-level", "E"]), 1);
    assert_eq!(count(wrapper, &["abc-1"]), 1);
}

#[test]
fn log_lines_after_a_large_json_dump_are_read() {
    let keys: Vec<String> = (0..500)
        .map(|i| format!("  \"key{i}\": \"value{i}\""))
        .collect();
    let error = "2026-12-29T17:00:01Z ERROR charge refused\n";
    let log = format!("{{\n{}\n}}\n{}", keys.join(",\n"), error.repeat(3));
    assert_eq!(count(&log, &["--min-level", "E"]), 3);
    // 1 + 500 + 1 lines of JSON come first
    let tmp = with_log(&log);
    assert!(run(tmp.path(), &["q", "--min-level", "E", "a.log"]).contains("a.log:503 "));
    assert!(run(tmp.path(), &["show", "a.log:503"]).contains("charge refused"));

    // Also when the dump itself is broken
    let broken = format!("{{\n{}\n oops\n}}\n{}", keys.join(",\n"), error.repeat(3));
    assert_eq!(count(&broken, &["--min-level", "E"]), 3);
}

#[test]
fn secrets_are_never_printed() {
    let varied: String = ["alpha", "beta", "gamma", "delta", "eta", "iota", "kappa", "mu", "nu", "xi"]
        .iter()
        .map(|w| format!("{{\"level\":\"error\",\"msg\":\"login password=hunter2 failed\",\"err\":\"no route {w}\"}}\n"))
        .collect();
    for log in [
        "2026-12-29T17:00:00Z INFO login password=hunter2 ok\n",
        "{\"level\":\"error\",\"msg\":\"Bearer hunter2kkkkkk now\",\"err\":\"x\"}\n",
        "api-1 | {\"level\":\"info\",\"password\":\"hunter2a\",\"msg\":\"login\"}\n",
        "2026-12-29T17:00:00Z INFO login access_token=hunter2b password=\"hunter2 c\" ok\n",
        "time=2026-12-29T17:00:00Z level=INFO msg=\"login\" password=\"hunter2g\" api_key=hunter2h\n",
        "{\"log\":\"{\\\"password\\\":\\\"hunter2i\\\"}\\n\",\"stream\":\"stderr\"}\n",
        "{\"password\":\"hunter2\",\"msg\":\"x\"}\n",
        varied.as_str(),
    ] {
        for args in [
            &["map"][..],
            &["map", "--json"],
            &["map", "--by", "password"],
            &["q"],
            &["q", "--json"],
            &["q", "--changes", "password"],
        ] {
            let out = on(log, args);
            assert!(!out.contains("hunter2"), "{args:?} {log}{out}");
        }
    }
    let shown = on("INFO user=ann password=\"a b\" order=7\n", &["q"]);
    assert!(
        shown.contains("user=ann password=\"<redacted>\" order=7"),
        "{shown}"
    );
}

#[test]
fn long_or_non_ascii_lines_do_not_crash_or_hang() {
    let cut = format!(
        "INFO ok\n2026-12-29T17:00:00Z - {} - ERRORéééééé\n",
        "x".repeat(70)
    );
    json(&cut, &["map"]);

    let numbers: Vec<String> = (0..200_000).map(|i| format!("k:{}", 10_000 + i)).collect();
    let start = Instant::now();
    json(&format!("INFO dump {}\n", numbers.join(" ")), &["map"]);
    json(&format!("ERROR dump {}\n", numbers.join(" ")), &["map"]);
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "{:?}",
        start.elapsed()
    );

    // A readable message is shown even when it takes many bytes
    let thai = "ชำระเงินไม่สำเร็จ บัตรเครดิตของลูกค้าหมดอายุ กรุณาติดต่อธนาคารผู้ออกบัตร";
    let log = format!("{{\"level\":\"error\",\"msg\":\"{thai}\"}}\n");
    assert!(on(&log, &["q"]).contains(thai));
    let long = format!(
        "{{\"level\":\"error\",\"msg\":\"charge refused {}\"}}\n",
        "z".repeat(900)
    );
    let out = on(&long, &["q"]);
    assert!(out.contains("charge refused") && out.len() < 400, "{out}");
}

#[test]
fn time_behind_a_job_or_container_name() {
    let logs = [
        "build\tRun tests\t2026-12-29T10:00:01.1234567Z ok\n",
        "api-7d9f-xk2 api 2026-12-29T10:00:01Z WARN slow\n",
        "https 2026-12-29T10:00:01.186641Z app/lb/50dc 10.0.0.1:2817 502 502\n",
    ];
    for log in logs {
        assert_eq!(count(log, &["--since", "2026-12-29T09:00:00Z"]), 1, "{log}");
        assert_eq!(count(log, &["--since", "2026-12-29T11:00:00Z"]), 0, "{log}");
    }
    for log in [
        "Expires 2027-01-01T00:00:00Z\n",
        "expires 2027-01-01T00:00:00Z\n",
        "next run is planned for 2027-01-01T00:00:00Z by cron\n",
        "[SCHEDULER] news x starting 2027-01-01T00:00:00Z\n",
    ] {
        assert_eq!(json(log, &["map"])["time_span"], Value::Null, "{log}");
    }
}

#[test]
fn logs_without_a_year_cross_new_year() {
    let log = "Dec 31 23:59:59 web app[1]: a\nJan  1 00:00:01 web app[1]: b\nJan  1 00:00:02 web app[1]: c\n";
    let v = json(log, &["map"]);
    assert_eq!(v["time_health"]["reversals"], 0, "{v}");
    assert_eq!(v["time_health"]["gaps_count"], 0, "{v}");
    assert_eq!(count(log, &["--around", "a.log:1", "--window", "1h"]), 3);
    assert_eq!(count(log, &["--since", "Dec 31 00:00:00"]), 3);
    assert_eq!(count(log, &["--since", "Jan 01 00:00:02"]), 1);
    assert_eq!(count(log, &["--until", "Jan 01 00:00:01"]), 2);
}

#[test]
fn exception_belongs_to_the_line_that_logged_it() {
    for (log, message, exception) in [
        ("2026-12-29 17:00:01,123 ERROR app: charge failed\nTraceback (most recent call last):\n  File \"/app/a.py\", line 3, in run\n    x()\nValueError: bad card\n", "charge failed", "ValueError: bad card"),
        ("2026-12-29T17:00:01.123+07:00 ERROR 1 --- [main] c.x.Pay : charge failed\n\njava.lang.IllegalStateException: boom\n\tat c.x.Pay.run(Pay.java:4)\n", "charge failed", "IllegalStateException: boom"),
        ("fail: Shop.PayController[0]\n      Charge refused for order\n      System.InvalidOperationException: gateway closed\n         at Shop.Pay.Run() in /app/Pay.cs:line 12\n", "Charge refused", "InvalidOperationException"),
        ("api-1  | 2026-12-29T10:18:28.640Z ERROR c.e.Repo - java.lang.IllegalStateException: boom\n\tat com.example.Repo.save(Repo.java:10)\napi-1  | 2026-12-29T10:18:29.640Z INFO ok\n", "Repo.java:10", "boom"),
        ("api-1  | Traceback (most recent call last):\n  File \"/app/a.py\", line 3, in <module>\n    run()\nValueError: bad\n", "a.py", "ValueError: bad"),
    ] {
        assert_eq!(count(log, &["--min-level", "E"]), 1, "{log}");
        let shown = run(with_log(log).path(), &["show", "a.log:1"]);
        assert!(shown.contains(message) && shown.contains(exception), "{shown}");
        assert_eq!(json(log, &["map"])["signals"].as_array().unwrap().len(), 1, "{log}");
    }
    let v = json("2026-12-29 17:00:01,123 ERROR app: charge failed\nTraceback (most recent call last):\n  File \"/app/a.py\", line 3, in run\nValueError: bad card\n", &["map"]);
    let sig = v["signals"][0]["signature"].as_str().unwrap();
    assert!(
        sig.contains("charge failed") && sig.contains("ValueError: bad card"),
        "{sig}"
    );

    let warn = "warn: Microsoft.AspNetCore.HttpsPolicy[3]\n      Failed to determine the https port for redirect.\n";
    assert_eq!(levels(warn), "W");
    // Healthy lines do not swallow a crash that follows them
    assert_eq!(levels("INFO ok\nTraceback (most recent call last):\n  File \"a.py\", line 3\nValueError: bad\n"), "IE");
}

#[test]
fn every_line_of_a_trace_opens_it() {
    let log = "INFO a\npanic: boom\n\ngoroutine 1 [running]:\nmain.main()\n\t/app/main.go:9 +0x1d\nINFO b\n";
    let tmp = with_log(log);
    for line in [2, 4, 6] {
        let out = run(tmp.path(), &["show", &format!("a.log:{line}")]);
        assert!(out.contains("panic: boom"), "{line}: {out}");
    }
}

#[test]
fn different_errors_stay_different_clusters() {
    let gcp = "{\"severity\":\"ERROR\",\"textPayload\":\"charge refused\"}\n{\"severity\":\"ERROR\",\"textPayload\":\"disk full\"}\n{\"severity\":\"ERROR\",\"jsonPayload\":{\"message\":\"db down\"}}\n";
    assert_eq!(json(gcp, &["map"])["signals"].as_array().unwrap().len(), 3);
}

#[test]
fn summary_and_noise_filter_keep_what_matters() {
    let log: String = (0..400)
        .map(|i| {
            let what = match i {
                200 => "ERROR java.lang.OutOfMemoryError: Metaspace".to_string(),
                _ if i % 50 == 0 => "INFO window=60s status=OK 0 errors err=0 fail=0".to_string(),
                _ => format!("INFO poll ok number {i}"),
            };
            format!("2026-12-29T10:{:02}:{:02}Z {what}\n", i / 60, i % 60)
        })
        .collect();
    let out = on(&log, &["q"]);
    assert!(
        out.lines().nth(1).unwrap().contains("OutOfMemoryError"),
        "{out}"
    );

    let log: String = (0..300)
        .map(|i| {
            let via = if i == 150 { "backup" } else { "primary" };
            format!(
                "2026-12-29T10:{:02}:{:02}Z INFO route changed via={via}\n",
                i / 60,
                i % 60
            )
        })
        .collect();
    let args = [
        "q",
        "--around",
        "a.log:152",
        "--window",
        "10s",
        "--no-noise",
    ];
    assert!(on(&log, &args).contains("via=backup"));
}

#[test]
fn shapes_do_not_split_on_numbers() {
    let log: String = (0..600)
        .map(|i| format!("   Compiling pkg-{i} v1.{}.{}\n", i % 7, i % 9))
        .collect();
    let v = json(&log, &["map"]);
    assert_eq!(v["shapes"][0]["count"], 600, "{v}");
}

#[test]
fn limits_are_said_out_loud() {
    // Notes survive a full answer
    let mut log = "ERROR first untimed\n".repeat(20);
    for i in 0..300 {
        log.push_str(&format!(
            "2026-12-29 17:00:{:02} INFO line {i} is here\n",
            i % 60
        ));
    }
    let out = on(&log, &["q", "--since", "2026-12-29T00:00:00Z"]);
    assert!(
        out.contains("20 records have no readable time") && out.len() <= 4096,
        "{out}"
    );

    // A change far into a long log
    let log: String = (0..60_000)
        .map(|i| {
            format!(
                "{{\"seq\":{i},\"state\":\"{}\"}}\n",
                if i < 55_000 { "up" } else { "down" }
            )
        })
        .collect();
    let out = on(&log, &["q", "--changes", "state"]);
    assert!(out.contains("a.log:55001"), "{out}");
    let out = on(&log, &["q", "--full"]);
    assert!(out.contains("+10000 more"), "{}", &out[out.len() - 200..]);

    // JSON plus its newline fits the budget
    let log: String = (0..300)
        .map(|i| format!("{{\"seq\":{},\"p\":\"xxxx\"}}\n", 1000 + i))
        .collect();
    for budget in 700..760 {
        let out = on(
            &log,
            &["q", "--json", "--budget-bytes", &budget.to_string()],
        );
        assert!(out.len() <= budget, "{budget}: {}", out.len());
    }
}

#[test]
fn handle_of_a_long_file_name_opens_with_its_folder() {
    let tmp = TempDir::new().unwrap();
    let name = "very-long-file-name-that-is-really-long-20261229.log";
    fs::create_dir(tmp.path().join("logs")).unwrap();
    fs::write(tmp.path().join("logs").join(name), "INFO a\nERROR boom\n").unwrap();
    let map = run(tmp.path(), &["map", &format!("logs/{name}")]);
    assert!(map.contains("lognav show <handle> logs\n"), "{map}");
    assert!(run(tmp.path(), &["show", &format!("{name}:2"), "logs"]).contains("boom"));
}

#[test]
fn empty_error_field_behind_a_clock_time_is_healthy() {
    let log = concat!(
        "10:01:02 {\"event\": \"poll\", \"ok\": true, \"err\": null}\n",
        "10:01:03 {\"event\": \"poll\", \"ok\": false, \"err\": \"boom\"}\n",
        "sent {\"err\": null}\n",
    );
    assert_eq!(levels(log), "-E-");
}

#[test]
fn handle_opens_the_right_record_when_a_file_has_rows_and_lines() {
    let tmp = with_log("[{\"m\":\"one\"},{\"m\":\"two\"}]\nplain three\n");
    let show = |h: &str| run(tmp.path(), &["show", h]);
    assert!(show("a.log:2").contains("plain three"));
    assert!(show("a.log#2").contains("two"));
    // No line 1 record: the row with that number is what was meant
    assert!(show("a.log:1").contains("one"));
    let around = |h: &str| run(tmp.path(), &["q", "--around", h, "--window", "0r", "a.log"]);
    assert!(around("a.log:2").contains("plain three"));
    assert!(around("a.log#2").contains("two") && !around("a.log#2").contains("three"));
}

#[test]
fn secrets_are_masked_before_text_is_shortened_or_grouped() {
    let secret = "q7Rz0fKe1WbX9zq7Rz0fKe1WbX9z";
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str, text: String| {
        let path = dir.path().join(name);
        std::fs::write(&path, text).unwrap();
        path.to_str().unwrap().to_string()
    };
    // The error text names the value only through another field of the same record
    let json = file(
        "a.jsonl",
        format!("{{\"level\":\"error\",\"msg\":\"bad {secret}\",\"apiKey\":\"{secret}\",\"max_tokens\":4096}}\n").repeat(3),
    );
    let text = file(
        "a.log",
        format!(
            "2026-01-02 03:04:05 ERROR db_pass={secret} port=8080 {}\n",
            "x".repeat(400)
        )
        .repeat(3),
    );
    let env = file(".env", format!("PLAIN={secret}\n"));
    file("k8s.yaml", format!("kind: Secret\ndata:\n  a: {secret}\n"));
    let all = dir.path().to_str().unwrap().to_string();
    for args in [
        vec!["map", &json],
        vec!["map", &json, "--by", "msg"],
        vec!["q", "bad", &json],
        vec!["q", "bad", &json, "--fields", "msg", "--json"],
        vec!["show", "a.jsonl#1", &json, "--full"],
        vec!["map", &text],
        vec!["q", "port", &text],
        vec!["map", &env],
        vec!["map", &all],
        vec!["q", "a|b", &all, "--full"],
    ] {
        let out = run(dir.path(), &args);
        assert!(!out.contains(&secret[..6]), "{args:?}: {out}");
    }
    assert!(run(dir.path(), &["q", "bad", &json]).contains("4096"));
    assert!(run(dir.path(), &["map", &all]).contains("2 credential file(s)"));
}

#[test]
fn secrets_stay_masked_in_hints_headers_and_config_files() {
    let secret = "q7Rz0fKe1WbX9z";
    let dir = tempfile::tempdir().unwrap();
    for (name, text) in [
        ("env.jsonl", r#"{"name":"DB_PASSWORD","value":"§"}"#),
        (
            "url.jsonl",
            r#"{"value":"https://application-service:§@db.test/"}"#,
        ),
        (
            "head.jsonl",
            r#"{"value":"x","headers":[["Cookie","sid=§"],["token","§"]],"raw":["Host","a","X-Api-Key","§"],"argv":["mysql","-p§"],"auth":["app","§"]}"#,
        ),
        (
            "again.jsonl",
            r#"{"value":"bad §","headers":{"Authorization":"Bearer §"}}"#,
        ),
        (
            "kube.jsonl",
            r#"{"value":"x","object":{"kind":"Secret","data":{"dsn":"§"}}}"#,
        ),
        (
            "pairs.jsonl",
            "{\"loc\":[\"body\",\"password\"],\"input\":\"§\"}\n{\"spec\":{\"name\":\"DB_PASSWORD\",\"value\":\"§\"}}\n",
        ),
        ("logcat.txt", "01-02 03:04:05.000 D/apiToken( 123): §\n"),
        (
            "raw.jsonl",
            r#"{"rawHeaders":["host","x","apikey","§"]}"#,
        ),
        (
            "sql.log",
            "2026-01-02 03:04:05,123 ERROR [main] app - (sqlite3.IntegrityError) failed\n[SQL: INSERT INTO users (email, password) VALUES (?, ?)]\n[parameters: ('b@x', '§')]\n",
        ),
        ("below.log", "Your new password is:\n\n  §\n"),
        ("app.ini", "[db]\npassword = two §\n"),
        ("app.toml", "password = \"\"\"\nS\n\"\"\"\nport = 80\n"),
        ("deploy.yaml", "env:\n- name: DB_PASSWORD\n  value: §\n"),
        ("Dockerfile", "ENV DB_PASSWORD §\n"),
    ] {
        std::fs::write(dir.path().join(name), text.replace('§', secret)).unwrap();
        for args in [
            vec!["q", name],
            vec!["q", name, "--json", "--full"],
            vec!["q", name, "-w", "value=missing"],
            vec!["q", name, "-w", "value=missing", "--json"],
            vec!["map", name],
        ] {
            let out = run(dir.path(), &args);
            assert!(!out.contains(&secret[..6]), "{args:?}: {out}");
        }
    }
    assert!(run(dir.path(), &["q", "app.toml"]).contains("port = 80"));
}

#[test]
fn changes_of_a_secret_are_counted_without_showing_it() {
    let dir = tempfile::tempdir().unwrap();
    let rows = ["q7Rz0fKe1", "SkyWire9", "q7Rz0fKe1"].map(|t| format!("{{\"token\":\"{t}\"}}\n"));
    std::fs::write(dir.path().join("a.jsonl"), rows.concat()).unwrap();
    let out = run(dir.path(), &["q", "a.jsonl", "--changes", "token"]);
    assert!(out.contains("transitions=2 unique=2"), "{out}");
    assert!(!out.contains("q7Rz") && !out.contains("SkyWire"), "{out}");
}

fn write_all(files: &[(&str, &str)]) -> TempDir {
    let tmp = TempDir::new().unwrap();
    for (name, text) in files {
        let path = tmp.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    tmp
}

#[test]
fn first_word_that_names_a_folder_is_the_pattern() {
    let tmp = write_all(&[
        ("a.log", "depot open\nshelf full\n"),
        ("b.log", "INFO b\n"),
        ("depot/c.log", "r1\nr2\nr3\n"),
        ("shed/d.log", "ERROR roof fell\nr5\n"),
        ("runs/r1/e.log", "e1\n"),
        ("runs/r2/f.log", "f1\nf2\n"),
    ]);
    let q = |args: &[&str]| run(tmp.path(), &[&["q"], args].concat());
    let count = |args: &[&str]| q(&[args, &["--count"]].concat());
    let dot = count(&[".", "a.log"]);
    assert!(dot.starts_with("matches=2 "), "{dot}");
    assert!(
        dot.contains("note: '.' read as the pattern; for the folder write './'"),
        "{dot}"
    );
    let word = count(&["depot", "a.log"]);
    assert!(word.starts_with("matches=1 "), "{word}");
    assert!(word.contains("for the folder write 'depot/'"), "{word}");
    let json: Value = serde_json::from_str(&q(&["depot", "a.log", "--json"])).unwrap();
    assert!(
        json["notes"][0].as_str().unwrap().contains("'depot' read"),
        "{json}"
    );

    // As before: a folder written as one, one path alone, files, `-e`, a word that is no path
    for (want, args) in [
        ("matches=5 ", &["depot/", "a.log"][..]),
        ("matches=5 ", &["./depot", "a.log"]),
        ("matches=5 ", &["depot/", "shed/"]),
        ("matches=3 ", &["runs/r1", "runs/r2"]),
        ("matches=3 ", &["depot"]),
        ("matches=11 ", &["."]),
        ("matches=3 ", &["a.log", "b.log"]),
        ("matches=2 ", &["-e", ".", "a.log"]),
        ("matches=1 ", &["shelf", "a.log"]),
    ] {
        let out = count(args);
        assert!(
            out.starts_with(want) && !out.contains("note"),
            "{args:?}: {out}"
        );
    }
    let absolute = tmp.path().join("depot").to_str().unwrap().to_string();
    let out = count(&[&absolute, "a.log"]);
    assert!(out.starts_with("matches=5 "), "{out}");

    // Another filter already selects the records: two folders are two folders, and it is said
    let out = count(&["depot", "shed", "--min-level", "E"]);
    assert!(out.starts_with("matches=1 "), "{out}");
    assert!(
        out.contains("note: 'depot' read as a folder; for a pattern use -e"),
        "{out}"
    );
    // A word in front of a file is a pattern, also next to a filter
    let out = count(&["depot", "a.log", "--around", "a.log:1", "--window", "5r"]);
    assert!(out.starts_with("matches=1 in 1 of 1 "), "{out}");
    assert!(out.contains("'depot' read as the pattern"), "{out}");

    // The commands that `map` suggests still open the folders
    for paths in [["depot", "shed"], ["shed", "a.log"], ["depot", "b.log"]] {
        let map = run(tmp.path(), &["map", paths[0], paths[1]]);
        let next = map.split("NEXT: ").nth(1).unwrap().trim();
        let q = next.split("lognav q ").nth(1).unwrap();
        let args: Vec<&str> = q.split_whitespace().collect();
        let out = run(tmp.path(), &[&["q"], &args[..]].concat());
        assert!(
            !out.contains("note") && !out.contains("matches=0"),
            "{next}: {out}"
        );
        if map.contains("roof") {
            assert!(out.contains("roof fell"), "{next}: {out}");
        }
    }
}

#[test]
fn note_about_the_first_word_is_masked() {
    let name = "api_key=q7Rz0fKe1WbX9zq7Rz0fKe";
    let tmp = write_all(&[("a.log", "one\n"), (&format!("{name}/b.log"), "two\n")]);
    for args in [
        vec!["q", name, "a.log"],
        vec!["q", name, "a.log", "--json"],
        vec!["q", name, "a.log", "--min-level", "E"],
    ] {
        let out = run(tmp.path(), &args);
        assert!(out.contains("note"), "{out}");
        assert!(!out.contains("q7Rz"), "{args:?}: {out}");
    }
}

#[test]
fn folder_walk_leaves_out_sources_docs_and_dependencies() {
    let boom = "ERROR kiln overheated\n";
    let logs = [
        "logs/app.log",
        "logs/app.log.1",
        "logs/plain",
        "logs/a.txt",
        "logs/a.out",
        "logs/a.err",
        "logs/a.csv",
        "logs/a.yaml",
        "logs/worker.js.log",
        // Real logs live in build output and in hidden folders
        "build/b.log",
        "out/o.log",
        "dist/logs/d.log",
        "target/surefire-reports/t.txt",
        ".cache/c.log",
    ];
    let other = [
        "README.md",
        "docs/page.html",
        "src/job.py",
        "src/Main.java",
        "web/App.TSX",
        ".git/hooks/pre-push.sample",
        "node_modules/kit/debug.log",
        "web/node_modules/kit/index.js",
        ".venv/lib/x.txt",
        "job/__pycache__/x.txt",
        "rust/target/debug/out.txt",
    ];
    let mut files: Vec<(&str, String)> = Vec::new();
    for (i, name) in logs.iter().chain(&other).enumerate() {
        files.push((name, format!("{boom}item {i}\n")));
    }
    let files: Vec<(&str, &str)> = files.iter().map(|(n, t)| (*n, t.as_str())).collect();
    let tmp = write_all(&files);
    fs::write(tmp.path().join("rust/target/.rustc_info.json"), "{}\n").unwrap();
    let map = run(tmp.path(), &["map", "."]);
    assert!(
        map.starts_with(&format!("MAP streams={} ", logs.len())),
        "{map}"
    );
    assert!(
        map.contains("skipped: 5 source/doc files, 6 dependency/VCS/cache folders\n"),
        "{map}"
    );
    let count = run(tmp.path(), &["q", "kiln", ".", "--count"]);
    assert!(
        count.starts_with(&format!("matches={} ", logs.len())),
        "{count}"
    );
    assert!(
        count.contains("not searched: 5 source/doc files"),
        "{count}"
    );
    assert!(
        count.contains("not searched: 6 dependency/VCS/cache folders"),
        "{count}"
    );
    let v: Value = serde_json::from_str(&run(tmp.path(), &["map", ".", "--json"])).unwrap();
    assert_eq!(v["skipped"]["source"], 5, "{v}");
    assert_eq!(v["skipped"]["folders"], 6, "{v}");

    // Named directly: always read
    for path in [
        "README.md",
        "src/job.py",
        ".git",
        "node_modules",
        "rust/target",
    ] {
        let out = run(tmp.path(), &["q", "kiln", path, "--count"]);
        assert!(out.starts_with("matches=1 "), "{path}: {out}");
    }
    let both = run(tmp.path(), &["q", "kiln", "logs", "src/job.py", "--count"]);
    assert!(both.starts_with("matches=10 "), "{both}");
}

#[test]
fn changes_do_not_cross_from_one_file_to_the_next() {
    let tmp = write_all(&[
        ("runs/r1.log", "gate=OPEN lamp=ON\ngate=OPEN lamp=OFF\n"),
        ("runs/r2.log", "gate=OPEN lamp=ON\ngate=OPEN  lamp=ON\n"),
        // The first value of a file is the last one of the file before it
        ("runs/r3.log", "lamp=ON gate=SHUT\nlamp=OFF gate=SHUT\n"),
    ]);
    let out = run(tmp.path(), &["q", "--changes", "lamp", "runs"]);
    assert!(out.contains("transitions=2 unique=2"), "{out}");
    assert!(out.contains("flaps: ON -> OFF (2x)\n"), "{out}");
    for row in [
        "runs/r1.log:1 [<init> -> ON]",
        "runs/r1.log:2 [ON -> OFF]",
        "runs/r2.log:1 [<init> -> ON]",
        "runs/r3.log:1 [<init> -> ON]",
        "runs/r3.log:2 [ON -> OFF]",
    ] {
        assert!(out.contains(row), "{row}: {out}");
    }
    assert!(!out.contains("r2.log:2"), "{out}");
    // --no-noise takes another way to the same rows
    let quiet = run(
        tmp.path(),
        &["q", "--changes", "lamp", "--no-noise", "runs"],
    );
    assert_eq!(quiet, out);
    let v = run(tmp.path(), &["q", "--changes", "lamp", "runs", "--json"]);
    let v: Value = serde_json::from_str(&v).unwrap();
    assert_eq!(v["transitions"], 2, "{v}");
    assert_eq!(v["changes"].as_array().unwrap().len(), 5, "{v}");
    let none = run(tmp.path(), &["q", "--changes", "nothing", "runs"]);
    assert!(none.contains("transitions=0 unique=0"), "{none}");
}

#[test]
fn a_change_is_not_buried_under_files_that_never_change() {
    let tmp = TempDir::new().unwrap();
    for i in 0..300 {
        let last = if i == 299 { "lamp=OFF n=0\n" } else { "" };
        let text = format!("host h{i} lamp=ON n={i}\n{last}");
        fs::write(tmp.path().join(format!("h{i:03}.log")), text).unwrap();
    }
    let out = run(tmp.path(), &["q", "--changes", "lamp", "."]);
    assert!(out.contains("h299.log:2 [ON -> OFF]"), "{out}");
    assert!(out.len() <= 4096 && out.contains("more changes"), "{out}");
}

#[test]
fn changes_of_a_secret_in_two_files_stay_masked() {
    let tmp = write_all(&[
        ("t/a.jsonl", "{\"token\":\"q7Rz0fKe1\"}\n"),
        (
            "t/b.jsonl",
            "{\"token\":\"SkyWire9\"}\n{\"token\":\"q7Rz0fKe1\"}\n",
        ),
    ]);
    for extra in [&[][..], &["--json"]] {
        let args = [&["q", "t", "--changes", "token"], extra].concat();
        let out = run(tmp.path(), &args);
        assert!(!out.contains("q7Rz") && !out.contains("SkyWire"), "{out}");
    }
    let out = run(tmp.path(), &["q", "t", "--changes", "token"]);
    assert!(out.contains("transitions=1 unique=2"), "{out}");
}

#[test]
fn count_says_how_many_files_match() {
    let tmp = write_all(&[
        ("d/a.log", "kiln hot\nkiln hot again\n"),
        ("d/b.log", "quiet b\n"),
        ("d/c.log", "kiln cold\n"),
    ]);
    let count = |pat: &str| run(tmp.path(), &["q", pat, "d", "--count"]);
    assert_eq!(count("kiln"), "matches=3 in 2 of 3 streams\n");
    assert_eq!(count("absent"), "matches=0 in 0 of 3 streams\n");
    assert_eq!(count("a|e|i|o"), "matches=4 in 3 of 3 streams\n");
    let v = run(tmp.path(), &["q", "kiln", "d", "--count", "--json"]);
    let v: Value = serde_json::from_str(&v).unwrap();
    assert_eq!(
        (&v["streams"], &v["matching_streams"]),
        (&3.into(), &2.into())
    );
}

#[test]
fn span_says_when_few_records_have_a_time() {
    let stamped = "2026-12-29T10:00:00Z start\n2026-12-29T10:00:05Z stop\n";
    let span = "span: 2026-12-29T10:00:00.000Z .. 2026-12-29T10:00:05.000Z (5s";
    let all = on(stamped, &["map"]);
    assert!(all.contains(&format!("{span})\n")), "{all}");
    let log = stamped.to_string() + &"plain row\n".repeat(40);
    let few = on(&log, &["map"]);
    assert!(
        few.contains(&format!("{span}, from 2 of 42 records)\n")),
        "{few}"
    );
}

#[test]
fn banner_with_spaced_equals_signs_keeps_its_words() {
    let map = on(
        "== stage two (kiln = oven)\n=== heat ===\nready user=ann\nready user=bob\nlamp =q7Rz0fKe\n",
        &["map"],
    );
    assert!(map.contains("text: == stage two (kiln ="), "{map}");
    assert!(map.contains("text: === heat ==="), "{map}");
    // A real pair still loses its value, also when it is written with a space
    assert!(map.contains("2x avg=14B    text: ready user=<v>"), "{map}");
    assert!(
        map.contains("text: lamp =<v>") && !map.contains("q7Rz"),
        "{map}"
    );
}

#[test]
fn padded_banners_of_any_width_are_one_shape() {
    let log: String = [3, 14, 155, 2000]
        .map(|n| format!("{:=^70}\n", format!(" {n} kilns fired ")))
        .concat();
    let map = on(&log, &["map"]);
    assert!(
        map.contains(" 4x avg=70B    text: === <n> kilns fired ===\n"),
        "{map}"
    );
}

#[test]
fn error_counters_without_a_level_are_warnings() {
    let secret = "q7Rz0fKe1WbX9zq7Rz0fKe1WbX9z";
    let log = format!(
        "gate total=50 busy=2 http5xx=7 OPEN api_key={secret}\n\
         gate total=39 busy=1 http5xx=12 OPEN api_key={secret}\n\
         tally: [ {{ state: \"ok\", count: 12 }}, {{ state: \"error\", count: 4 }} ]\n"
    );
    let map = on(&log, &["map"]);
    assert!(map.contains("2x [W] http5xx=<n> @a.log:1..:2\n"), "{map}");
    assert!(
        map.contains("1x [W] state: \"error\", count: <n> @a.log:3\n"),
        "{map}"
    );
    assert!(!map.contains("q7Rz"), "{map}");

    let healthy = concat!(
        "gate total=50 busy=2 http5xx=0 OPEN\n",
        "tally: [ { state: \"ok\", count: 12 }, { state: \"error\", count: 0 } ]\n",
        "INFO tally http5xx=9 since the start\n",
        "limits retry_on_5xx=3 max_5xx=50 alert_http5xx=10 p5xx=7 http5xx=9ms http5xx=0.5\n",
        "pointer action=DOWN lane-a=UP lane-b=DOWN\n",
        "copied 5xx=errors http5xx= done\n",
    );
    assert_eq!(levels(healthy), "--I---");
    let map = on(healthy, &["map"]);
    assert!(map.contains("SIGNALS clusters=0 "), "{map}");
}

#[test]
fn fat_fields_of_one_size_keep_one_order() {
    let blob = "x y ".repeat(300);
    let line = serde_json::json!({"mango": blob, "apple": blob, "peach": blob, "grape": blob, "melon": blob});
    let log = with_log(&format!("{line}\n{line}\n"));
    let first = run(log.path(), &["map", "a.log"]);
    assert!(first.contains("apple~"), "{first}");
    for _ in 0..12 {
        assert_eq!(run(log.path(), &["map", "a.log"]), first);
    }
}
