use std::{
    io::Write,
    process::{Command, Stdio},
};

#[test]
fn invalid_request_emits_exactly_one_structured_json_error_to_stdout() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_csp-document-cli"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("CLI process");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(b"{}")
        .expect("request input");
    let output = child.wait_with_output().expect("CLI output");

    assert!(!output.status.success());
    let stdout = std::str::from_utf8(&output.stdout).expect("UTF-8 stdout");
    assert_eq!(stdout.lines().count(), 1);
    let response: serde_json::Value = serde_json::from_str(stdout).expect("one JSON response");
    assert_eq!(response["schema_version"], "1.0");
    assert_eq!(response["ok"], false);
    assert_eq!(response["error"]["code"], "INVALID_REQUEST");
    assert!(std::str::from_utf8(&output.stderr)
        .expect("UTF-8 stderr")
        .contains("INVALID_REQUEST"));
}
