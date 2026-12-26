use super::*;

#[test]
fn health_readers_wait_five_seconds_and_never_create_or_modify_the_database() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("diagnostic.db");
    assert_eq!(
        open_health_reader(&path).unwrap_err().code,
        "HEALTH_DB_MISSING"
    );
    assert!(!path.exists());
    Connection::open(&path)
        .unwrap()
        .execute_batch("CREATE TABLE t(n)")
        .unwrap();
    let reader = open_health_reader(&path).unwrap();
    let wait: i64 = reader
        .pragma_query_value(None, "busy_timeout", |row| row.get(0))
        .unwrap();
    assert_eq!(wait, 5_000);
    assert!(reader.is_readonly("main").unwrap());
}

#[test]
fn integrity_check_yields_while_the_report_lock_is_held() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("daily.sqlite3");
    let connection = Connection::open(&file).unwrap();
    let check = || quick_check_yielding(&connection, &file, "daily");
    assert!(matches!(check(), QuickCheckOutcome::Ok));
    let lock = ReportLock::acquire(&file, "daily", Duration::ZERO).unwrap();
    assert!(matches!(check(), QuickCheckOutcome::Deferred));
    drop(lock);
    assert!(matches!(check(), QuickCheckOutcome::Ok));
    assert!(quick_check(&connection));
}
