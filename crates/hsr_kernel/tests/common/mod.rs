// Query this test process only; never include the monitoring subprocess in elapsed kernel time.
pub(crate) fn private_bytes() -> Option<u64> {
    if !cfg!(windows) {
        return None;
    }
    let query = format!(
        "(Get-Process -Id {} -ErrorAction Stop).PrivateMemorySize64",
        std::process::id()
    );
    let out = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &query])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(
        String::from_utf8(out.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap(),
    )
}
