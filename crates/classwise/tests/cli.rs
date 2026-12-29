use std::process::Command;

#[test]
fn missing_root_exits_with_code_2() {
    let missing = std::env::temp_dir().join("cw-definitely-does-not-exist-xyz-999999");
    let output = Command::new(env!("CARGO_BIN_EXE_cw"))
        .args(["sig", "Foo", "--root"])
        .arg(&missing)
        .output()
        .expect("cw binary must execute");

    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("does not exist"),
        "expected missing root error in stderr, got: {stderr}"
    );
}

#[test]
fn help_mentions_bytecode_and_invokedynamic_limitation() {
    let output = Command::new(env!("CARGO_BIN_EXE_cw"))
        .arg("--help")
        .output()
        .expect("cw binary must execute");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains(".class"));
    assert!(stdout.contains("RuntimeVisibleAnnotations"));
    assert!(stdout.contains("invokedynamic"));
}
