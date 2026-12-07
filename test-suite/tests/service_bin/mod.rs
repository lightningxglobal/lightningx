use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

pub fn path(name: &'static str) -> PathBuf {
    static BUILT: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();

    let test_exe = std::env::current_exe().expect("locate integration test executable");
    let profile_dir = test_exe
        .parent()
        .and_then(Path::parent)
        .expect("locate Cargo profile directory");
    let profile = profile_dir
        .file_name()
        .and_then(|name| name.to_str())
        .expect("read Cargo profile directory name");
    let profile = if profile == "debug" { "dev" } else { profile };

    // LT_PREBUILT=1: the runner already built every binary, so skip the
    // per-test cargo call (parallel test processes would queue on the
    // target-dir lock).
    let prebuilt = std::env::var_os("LT_PREBUILT").is_some_and(|v| v == "1");
    let mut built = BUILT.get_or_init(Mutex::default).lock().unwrap();
    if !prebuilt && !built.contains(name) {
        // Cargo only exposes CARGO_BIN_EXE_* for binaries in the test's own package.
        let target = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .parent()
            .expect("locate Cargo target directory");
        let mut build = Command::new(env!("CARGO"));
        build
            .current_dir(crate::common::workspace_root())
            .args(["build", "--locked", "--profile", profile, "--bin", name])
            .arg("--target-dir")
            .arg(target);
        if let Ok(triple) = profile_dir
            .parent()
            .expect("locate target profile parent")
            .strip_prefix(target)
        {
            if !triple.as_os_str().is_empty() {
                build.arg("--target").arg(triple);
            }
        }

        let status = build.status().expect("run Cargo to build test service");
        assert!(status.success(), "failed to build {name}: {status}");
        built.insert(name);
    }

    profile_dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}
