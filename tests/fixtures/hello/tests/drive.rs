//! An integration test that drives the binary through the path cargo bakes in (`CARGO_BIN_EXE_hello`).

#[test]
fn the_binary_runs() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_hello")).output().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("hello "));
}
