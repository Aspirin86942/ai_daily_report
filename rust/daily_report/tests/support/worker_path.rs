use std::path::{Path, PathBuf};

pub fn pdf_worker() -> PathBuf {
    let directory = std::env::var_os("AI_DAILY_TEST_WORKER_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| cargo_profile_dir(&std::env::current_exe().unwrap()).to_owned());
    directory.join(format!(
        "ai-daily-pdf-worker{}",
        std::env::consts::EXE_SUFFIX
    ))
}

pub(super) fn cargo_profile_dir(test_executable: &Path) -> &Path {
    let test_dir = test_executable.parent().expect("test executable directory");
    // Cargo runs tests from <profile>/deps or <profile>/build/<package>/<hash>/out.
    let profile_child = if test_dir.ends_with("out") {
        test_dir
            .ancestors()
            .find(|dir| dir.ends_with("build"))
            .unwrap_or(test_dir)
    } else {
        test_dir
    };
    profile_child.parent().expect("Cargo profile directory")
}
