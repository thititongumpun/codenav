//! Settings nobody reads in `ls`, and the scripts of workflow steps.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use wire::engine::{run_ls, run_trace_with_kind};
use wire::format::{format_ls_text, format_trace_text};
use wire::model::ContractKind::{self, Env};
use wire::model::LsResult;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Workspace(PathBuf);

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn mk(files: &[(&str, &str)]) -> Workspace {
    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = Workspace(std::env::temp_dir().join(format!("wire-config-{}-{}", std::process::id(), id)));
    for (path, body) in files {
        let path = ws.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    ws
}

impl Workspace {
    fn ls(&self, kind: Option<ContractKind>) -> LsResult {
        run_ls(kind, std::slice::from_ref(&self.0))
    }

    /// The names `ls --kind env` lists.
    fn keys(&self) -> Vec<String> {
        self.ls(Some(Env)).contracts.into_iter().map(|c| c.anchor).collect()
    }

    fn trace(&self, key: &str) -> String {
        let res = run_trace_with_kind(key, Some(Env), std::slice::from_ref(&self.0));
        format_trace_text(&res, 4096, false)
    }

    /// `ROLE line` of every hit on `key`
    fn rows(&self, key: &str) -> Vec<String> {
        let res = run_trace_with_kind(key, Some(Env), std::slice::from_ref(&self.0));
        res.hits.iter().map(|h| format!("{} {}", h.role, h.line)).collect()
    }
}

const PIPELINE: &str = "\
name: ship
env:
  LANTERN_HOST: lamps.test
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - uses: some/action@v1
        with:
          target: prod
";

#[test]
fn ls_leaves_out_dotted_keys_that_nothing_reads() {
    let ws = mk(&[
        (".github/workflows/ship.yml", PIPELINE),
        (
            "compose.yml",
            "services:\n  lamp:\n    image: lamp:1\n    restart: always\n    environment:\n      LAMP_MODE: warm\n",
        ),
        (
            "k8s/lamp.yaml",
            "kind: Deployment\nmetadata:\n  name: lamp\nspec:\n  replicas: 2\n",
        ),
        ("tool.toml", "[build]\nbin = \"./out\"\n"),
        ("lamps.properties", "lamp.colour=red\n"),
        ("dotted.env", "lamp.level=3\n"),
    ]);
    let res = ws.ls(Some(Env));
    let dotted: Vec<&str> = res
        .contracts
        .iter()
        .map(|c| c.anchor.as_str())
        .filter(|a| a.contains('.'))
        .collect();
    // a variable of an env file is no path, whatever its name looks like
    assert_eq!(dotted, ["lamp.level"]);
    for key in ["LANTERN_HOST", "LAMP_MODE"] {
        assert!(res.contracts.iter().any(|c| c.anchor == key), "{key}");
    }

    let left_out = [
        "build.bin",
        "jobs.build.runs-on",
        "jobs.build.steps.with.target",
        "lamp.colour",
        "metadata.name",
        "services.lamp.image",
        "services.lamp.restart",
        "spec.replicas",
    ];
    let names: Vec<&str> = res.unread.iter().map(|c| c.anchor.as_str()).collect();
    assert_eq!(names, left_out);

    // The count stays when the budget is tight, and what it says holds.
    let line = "left out: 8 dotted config keys that nothing reads (--full lists them)\n";
    let text = format_ls_text(&res, 200, false);
    assert!(text.contains(line) && text.len() <= 200, "{text}");
    let full = format_ls_text(&res, 4096, true);
    let json = serde_json::to_string(&res).unwrap();
    for key in left_out {
        assert!(!text.contains(key), "{text}");
        assert!(full.contains(key), "{full}");
        assert!(json.contains(key), "{json}");
        assert!(ws.trace(key).contains("[CONFIG_DEF]"), "{key}");
    }
    assert_eq!(ws.ls(None).unread.len(), 8);
}

#[test]
fn ls_lists_left_out_keys_when_there_is_nothing_else() {
    let ws = mk(&[("tool.toml", "[build]\nbin = \"./out\"\n")]);
    let res = ws.ls(Some(Env));
    let text = format_ls_text(&res, 4096, false);
    assert!(text.contains("left out: 1 dotted config key that nothing reads"), "{text}");
    assert!(format_ls_text(&res, 4096, true).contains("build.bin"));
}

#[test]
fn ls_keeps_dotted_keys_that_something_reads() {
    let ws = mk(&[
        (
            "src/main/resources/application.yml",
            "app:
  lamp:
    glow: 1
    topic: lamps.lit
    cron: daily
    dim-after: 5
    spare: 0
  shade:
    colour: red
  relay: ${app.lamp.spare}
",
        ),
        (
            "src/main/java/Lamp.java",
            "class Lamp {
  @Value(\"${app.lamp.glow}\") String glow;
  @KafkaListener(topics = \"${app.lamp.topic}\") void lit(String m) {}
  @Scheduled(cron = \"${app.lamp.cron:none}\") void tick() {}
  static final String DIM = \"app.lamp.dimAfter\";
}
",
        ),
        (
            "src/main/java/Shade.java",
            "@ConfigurationProperties(\"app.shade\")\nclass Shade {}\n",
        ),
    ]);
    let keys = ws.keys();
    for key in [
        "app.lamp.glow",
        "app.lamp.topic",
        "app.lamp.cron",
        "app.lamp.dim-after",
        "app.lamp.spare",
        "app.shade.colour",
    ] {
        assert!(keys.iter().any(|k| k == key), "{key} in {keys:?}");
    }
    assert!(!keys.iter().any(|k| k == "app.relay"), "{keys:?}");
}

#[test]
fn a_step_that_starts_with_its_script_keeps_the_keys_beside_it() {
    let ws = mk(&[(
        ".github/workflows/ship.yml",
        "env:
  LANTERN_HOST: lamps.test
jobs:
  build:
    steps:
      - run: |
          echo \"${LANTERN_HOST}/lamp\"
          FAKE: not a key
        env:
          LANTERN_HOST: ${{ env.LANTERN_HOST }}
          LAMP_COLOUR: red
      - run: > # folded
          echo ${LAMP_COLOUR:-blue}
        shell: bash
      - run: echo ${LAMP_COLOUR}
      - name: last
        run: |
          # not a read: ${LANTERN_HOST}
          echo ${{ env.LANTERN_HOST }}
        env:
          LAMP_SIZE: 3
",
    )]);
    assert_eq!(
        ws.rows("LANTERN_HOST"),
        ["CONFIG_DEF 2", "CONFIG_DEF 10", "CONFIG_READ 7", "CONFIG_READ 10", "CONFIG_READ 19"]
    );
    assert_eq!(
        ws.rows("LAMP_COLOUR"),
        ["CONFIG_DEF 11", "CONFIG_READ 13", "CONFIG_READ 15"]
    );
    assert_eq!(ws.rows("LAMP_SIZE"), ["CONFIG_DEF 21"]);
    assert_eq!(ws.rows("jobs.build.steps.shell"), ["CONFIG_DEF 14"]);
    assert!(ws.rows("FAKE").is_empty());
}

#[test]
fn names_a_script_sets_itself_are_not_reads() {
    let ws = mk(&[(
        ".github/workflows/ship.yml",
        "env:
  LAMP_TAG: v1
jobs:
  build:
    steps:
      - run: |
          OUT=lamp; echo ${OUT}
          for part in base shade; do echo ${part}; done
          cat list | while IFS=, read -r row col; do echo ${row} ${col}; done
          test -f list || kind=none
          echo ${kind}
          LAMP_TAG=${LAMP_TAG:-v0}
          echo ${LAMP_TAG} ${env:LAMP_WIN} ${list[0]}
          echo \"BUILD_ID=7\" >> $GITHUB_ENV
      - run: |
          echo ${BUILD_ID} ${LAMP_TAG} ${LAMP_NOWHERE}
      - with:
          note: |
            text ${LAMP_NOTE}
",
    )]);
    let keys = ws.keys();
    for local in ["OUT", "part", "row", "col", "kind", "BUILD_ID", "env", "list", "LAMP_WIN", "LAMP_NOTE"] {
        assert!(!keys.iter().any(|k| k == local), "{local} in {keys:?}");
    }
    assert_eq!(ws.rows("LAMP_TAG"), ["CONFIG_DEF 2", "CONFIG_READ 12", "CONFIG_READ 16"]);
    assert_eq!(ws.rows("LAMP_NOWHERE"), ["CONFIG_READ 16"]);

    let ws = mk(&[(
        "ship.yml",
        "steps:
  - run: |
      export ONE=1 TWO=2; echo ${ONE} ${TWO}
      read -r -p \"tag? \" TAG; echo ${TAG}
      if ! STATE=$(cat state); then echo ${STATE}; fi
      for ((n=0; n<3; n++)); do echo ${n}; done
      echo \\${KEPT} $${MAKE_VAR} ${LAMP_ONE}${LAMP_TWO}
      echo ${RANDOM} ${LINENO} ${BASH_SOURCE} ${SECONDS} ${OSTYPE}
",
    )]);
    let res = ws.ls(Some(Env));
    let orphans: Vec<&str> = res.contracts.iter().filter(|c| c.orphan).map(|c| c.anchor.as_str()).collect();
    assert_eq!(orphans, ["LAMP_ONE", "LAMP_TWO"]);
}

#[test]
fn new_rows_of_a_workflow_step_hide_secrets() {
    let ws = mk(&[
        (
            ".github/workflows/ship.yml",
            "jobs:
  build:
    steps:
      - run: |
          curl -H \"Authorization: Bearer q8Zt3LmX0vR7sKd2\" ${LAMP_URL}
          LAMP_PASSWORD=q8Zt3LmX0vR7sKd2 ./lamp ${LAMP_URL}
          ./lamp --password \\
            q8Zt3LmX0vR7sKd2 ${LAMP_URL}
          ./lamp ${LAMP_TOKEN:-q8Zt3LmX0vR7sKd2}
        env:
          LAMP_API_KEY: q8Zt3LmX0vR7sKd2
      - note: |
          about the entry
        name: lamp_password
        value: q8Zt3LmX0vR7sKd2
",
        ),
        (
            "k8s/secret.yaml",
            "kind: Secret\nstringData:\n  run: |\n    q8Zt3LmX0vR7sKd2 ${LAMP_URL}\n",
        ),
    ]);
    let roots = std::slice::from_ref(&ws.0);
    let mut out = serde_json::to_string(&ws.ls(None)).unwrap();
    for key in ["LAMP_URL", "LAMP_TOKEN", "LAMP_API_KEY", "jobs.build.steps.value"] {
        let res = run_trace_with_kind(key, Some(Env), roots);
        assert!(!res.hits.is_empty(), "{key}");
        out += &serde_json::to_string(&res).unwrap();
        out += &format_trace_text(&res, 4096, true);
    }
    assert!(!out.contains("q8Zt3LmX"), "{out}");
}
