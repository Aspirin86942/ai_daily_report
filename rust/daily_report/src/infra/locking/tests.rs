use super::*;

#[test]
fn a_shared_probe_coexists_with_readers_but_excludes_a_writer() {
    const CHILD_DB: &str = "AI_DAILY_TEST_SHARED_PROBE_DB";
    let scope = "test";
    if let Some(database) = std::env::var_os(CHILD_DB) {
        let database = Path::new(&database);
        assert!(!ReportLock::is_held(database, scope));
        assert!(matches!(
            ReportLock::acquire(database, scope, Duration::ZERO),
            Err(error) if error.code == "REPORT_ALREADY_RUNNING"
        ));
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("reports.sqlite3");
    drop(ReportLock::acquire(&database, scope, Duration::ZERO).unwrap());
    let path = ReportLock::lock_path(&database, scope, false)
        .unwrap()
        .unwrap();
    let reader = File::open(&path).unwrap();
    reader.try_lock_shared().unwrap();
    assert!(!ReportLock::is_held(&database, scope));
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child
        .arg("--exact")
        .arg("infra::locking::tests::a_shared_probe_coexists_with_readers_but_excludes_a_writer")
        .env(CHILD_DB, &database);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        child.creation_flags(0x0800_0000);
    }
    let output = child.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    reader.unlock().unwrap();
    drop(reader);
    let owner = ReportLock::acquire(&database, scope, Duration::ZERO).unwrap();
    assert!(ReportLock::is_held(&database, scope));
    drop(owner);
    assert!(!ReportLock::is_held(&database, scope));
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let _unreadable = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(path)
            .unwrap();
        assert!(!ReportLock::is_held(&database, scope));
        assert!(matches!(
            ReportLock::acquire(&database, scope, Duration::ZERO),
            Err(error) if error.code == "IO_FAILED"
        ));
    }
}
