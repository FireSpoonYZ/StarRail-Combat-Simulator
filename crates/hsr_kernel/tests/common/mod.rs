// Query this test process only; never include the monitoring subprocess in elapsed kernel time.
pub(crate) fn private_bytes() -> Option<u64> {
    process_bytes().map(|(private, _)| private)
}

pub(crate) fn process_bytes() -> Option<(u64, u64)> {
    process_and_peak_bytes().map(|(current, _)| current)
}

pub(crate) fn process_and_peak_bytes() -> Option<((u64, u64), (u64, u64))> {
    if !cfg!(windows) {
        return None;
    }
    let query = format!(
        "$p = Get-Process -Id {} -ErrorAction Stop; $p.PrivateMemorySize64; $p.WorkingSet64; \
         $p.PeakPagedMemorySize64; $p.PeakWorkingSet64",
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
    let result = String::from_utf8(out.stdout).unwrap();
    let mut bytes = result.lines().map(|s| s.trim().parse().unwrap());
    let mut pair = || (bytes.next().unwrap(), bytes.next().unwrap());
    Some((pair(), pair()))
}
