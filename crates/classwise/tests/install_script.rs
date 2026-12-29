//! Runs the repository's install.sh in a temp HOME with stubbed curl, uname and cargo.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const BINS: [&str; 4] = ["wire", "twgrep", "cw", "lognav"];
const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../install.sh");
const GOOD: &str = "#!/bin/sh\necho new\n";
const OLD: &str = "#!/bin/sh\necho old\n";
const BROKEN: &str = "#!/missing/ld-interpreter\n";

struct Sandbox {
    dir: PathBuf,
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn write_exec(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

impl Sandbox {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("cw-install-{label}-{nanos}"));
        let sandbox = Self { dir };
        fs::create_dir_all(sandbox.path("home")).unwrap();
        fs::create_dir_all(sandbox.path("work")).unwrap();
        fs::create_dir_all(sandbox.path("tmp")).unwrap();
        write_exec(
            &sandbox.path("stubs/uname"),
            "#!/bin/sh\n[ \"$1\" = -s ] && echo Linux || echo \"${STUB_ARCH:-x86_64}\"\n",
        );
        // curl -fsSL <url> -o <file>
        write_exec(
            &sandbox.path("stubs/curl"),
            &format!("#!/bin/sh\ncp \"{}/release/${{2##*/}}\" \"$4\"\n", sandbox.dir.display()),
        );
        write_exec(&sandbox.path("stubs/cargo"), "#!/bin/sh\necho ran >\"$HOME/cargo-ran\"\n");
        sandbox
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.join(rel)
    }

    fn bin(&self, name: &str) -> PathBuf {
        self.path("home/.local/bin").join(name)
    }

    fn install_old(&self) {
        for bin in BINS {
            write_exec(&self.bin(bin), OLD);
        }
    }

    /// Publishes a fake release; `broken` binaries cannot start.
    fn release(&self, broken: &[&str]) {
        let payload = self.path("payload");
        for bin in BINS {
            let text = if broken.contains(&bin) { BROKEN } else { GOOD };
            write_exec(&payload.join(bin), text);
        }
        let release = self.path("release");
        fs::create_dir_all(&release).unwrap();
        let script = "tar -czf \"$1/$2\" -C \"$3\" wire twgrep cw lognav && cd \"$1\" && \
                      { sha256sum \"$2\" 2>/dev/null || shasum -a 256 \"$2\"; } >SHA256SUMS.txt";
        let status = Command::new("sh")
            .args(["-c", script, "sh"])
            .arg(&release)
            .arg("codenav-x86_64-unknown-linux-gnu.tar.gz")
            .arg(&payload)
            .status()
            .unwrap();
        assert!(status.success());
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new("bash");
        cmd.current_dir(self.path("work"))
            .env_clear()
            .env("HOME", self.path("home"))
            .env("TMPDIR", self.path("tmp"))
            .env("PATH", format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", self.path("stubs").display()))
            .stdin(Stdio::null());
        cmd
    }

    /// `curl ... | bash`: the script is on stdin and has no path.
    fn piped(&self) -> Output {
        self.command().stdin(fs::File::open(SCRIPT).unwrap()).output().unwrap()
    }

    fn run(&self, name: &str) -> String {
        let out = Command::new(self.bin(name)).output().unwrap();
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn assert_all(&self, version: &str) {
        for bin in BINS {
            assert_eq!(self.run(bin), version, "{bin}");
        }
        let entries = fs::read_dir(self.path("home/.local/bin")).unwrap().count();
        assert_eq!(entries, BINS.len(), "staged files were left behind");
        assert_eq!(fs::read_dir(self.path("tmp")).unwrap().count(), 0, "temp dir was left behind");
    }
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn piped_install_replaces_old_binaries_and_creates_a_fresh_prefix() {
    let s = Sandbox::new("good");
    s.release(&[]);
    let out = s.piped();
    assert!(out.status.success(), "{}", text(&out));
    s.assert_all("new");
    s.install_old();
    let out = s.piped();
    assert!(out.status.success() && text(&out).contains("Done!"), "{}", text(&out));
    s.assert_all("new");
}

#[test]
fn binaries_that_cannot_run_leave_the_old_ones_in_place() {
    for broken in [&BINS[..], &["lognav"]] {
        let s = Sandbox::new("broken");
        s.install_old();
        s.release(broken);
        let out = s.piped();
        assert!(!out.status.success(), "{}", text(&out));
        assert!(text(&out).contains("does not run") && !text(&out).contains("Done!"), "{}", text(&out));
        s.assert_all("old");
    }
}

#[test]
fn checksum_mismatch_changes_nothing() {
    let s = Sandbox::new("checksum");
    s.install_old();
    s.release(&[]);
    let sums = s.path("release/SHA256SUMS.txt");
    fs::write(&sums, format!("{} codenav-x86_64-unknown-linux-gnu.tar.gz\n", "0".repeat(64))).unwrap();
    let out = s.piped();
    assert!(!out.status.success() && text(&out).contains("SHA-256 mismatch"), "{}", text(&out));
    s.assert_all("old");
}

#[test]
fn an_unrelated_cargo_project_is_never_built() {
    for from_source in [true, false] {
        let s = Sandbox::new("unrelated");
        s.install_old();
        fs::copy(SCRIPT, s.path("work/install.sh")).unwrap();
        fs::write(s.path("work/Cargo.toml"), "[package]\nname=\"other\"\n").unwrap();
        let mut cmd = s.command();
        cmd.arg("./install.sh").env("STUB_ARCH", "aarch64");
        if from_source {
            cmd.arg("--from-source");
        }
        let out = cmd.output().unwrap();
        assert!(!out.status.success(), "{}", text(&out));
        assert!(!s.path("home/cargo-ran").exists(), "cargo was started");
        s.assert_all("old");
    }
}

#[test]
fn source_builds_install_only_what_was_built() {
    let s = Sandbox::new("source");
    s.install_old();
    fs::copy(SCRIPT, s.path("work/install.sh")).unwrap();
    fs::write(s.path("work/Cargo.toml"), "[workspace]\n").unwrap();
    for name in ["wire", "classwise"] {
        fs::create_dir_all(s.path("work/crates").join(name)).unwrap();
    }
    let run = || s.command().args(["./install.sh", "--from-source"]).output().unwrap();

    let out = run();
    assert!(!out.status.success() && text(&out).contains("wire"), "{}", text(&out));
    s.assert_all("old");

    for bin in BINS {
        write_exec(&s.path("work/target/release").join(bin), GOOD);
    }
    let out = run();
    assert!(out.status.success(), "{}", text(&out));
    s.assert_all("new");
}

#[test]
fn a_directory_in_the_way_is_an_error() {
    let s = Sandbox::new("directory");
    s.install_old();
    s.release(&[]);
    fs::remove_file(s.bin("lognav")).unwrap();
    fs::create_dir(s.bin("lognav")).unwrap();
    let out = s.piped();
    assert!(!out.status.success() && text(&out).contains("is a directory"), "{}", text(&out));
    assert_eq!(s.run("wire"), "old");
    assert_eq!(fs::read_dir(s.bin("lognav")).unwrap().count(), 0);
}

#[test]
fn path_hint_ignores_a_trailing_slash() {
    let s = Sandbox::new("slash");
    s.release(&[]);
    let home = s.path("home");
    let run = |prefix: &str, on_path: &str| {
        let path = format!("{}:/usr/bin:/bin:{on_path}", s.path("stubs").display());
        let out = s
            .command()
            .arg(SCRIPT)
            .env("PREFIX", prefix)
            .env("PATH", path)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        text(&out)
    };
    let bin = home.join("bin").display().to_string();
    assert!(!run(&format!("{bin}/"), &bin).contains("not in your PATH"));
    assert!(!run(&bin, &format!("{bin}/")).contains("not in your PATH"));
    assert!(run(&bin, "/opt/bin").contains("not in your PATH"));
}

#[test]
fn missing_home_is_explained_and_prefix_replaces_it() {
    let s = Sandbox::new("home");
    s.release(&[]);
    let out = s.command().arg(SCRIPT).env_remove("HOME").output().unwrap();
    assert!(!out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("PREFIX") && !text(&out).contains("unbound"), "{}", text(&out));

    let help = s.command().args([SCRIPT, "--help"]).env_remove("HOME").output().unwrap();
    assert!(help.status.success(), "{}", text(&help));

    let out = s
        .command()
        .arg(SCRIPT)
        .env_remove("HOME")
        .env("PREFIX", s.path("home/.local/bin"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    s.assert_all("new");
}
