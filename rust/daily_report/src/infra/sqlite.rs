use super::{fs::reject_redirects, locking::ReportLock};
use crate::ReportError;
use rusqlite::{Connection, OpenFlags, Transaction};
use std::{
    path::Path,
    sync::mpsc::{channel, RecvTimeoutError},
    time::Duration,
};

pub fn open_read_only(
    path: &Path,
    busy_timeout: Duration,
    redirect_code: &'static str,
    missing_code: &'static str,
) -> Result<Connection, ReportError> {
    reject_redirects(path, redirect_code)?;
    if !path.is_file() {
        return Err(ReportError::new(missing_code, "数据库文件不存在"));
    }
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    connection.busy_timeout(busy_timeout)?;
    Ok(connection)
}

/// 健康检查只读已有文件，业务库与扫描索引使用相同的等待时间和路径错误。
pub(crate) fn open_health_reader(path: &Path) -> Result<Connection, ReportError> {
    open_read_only(
        path,
        Duration::from_secs(5),
        "HEALTH_PATH_REDIRECTED",
        "HEALTH_DB_MISSING",
    )
}

pub(crate) fn check_db_path(path: &Path, code: &'static str) -> Result<(), ReportError> {
    reject_redirects(path, code).map_err(|error| ReportError::new(code, error.message))
}

/// SQLite 的 BLOB 偏移和字节长度取决于数据库编码，只有 UTF-8 能直接使用 Rust 字符串偏移。
pub(crate) fn uses_utf8(connection: &Connection) -> rusqlite::Result<bool> {
    connection.pragma_query_value(None, "encoding", |row| {
        Ok(row.get_ref(0)?.as_str()? == "UTF-8")
    })
}

pub fn open_read_only_nolock(path: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
}

/// SQLite 空文件名创建连接私有的临时数据库，可按需使用临时存储，关闭时删除。
pub(crate) fn open_temporary_index() -> rusqlite::Result<Connection> {
    Connection::open("")
}

pub(crate) fn open_read_write_index(
    path: &Path,
    redirect_code: &'static str,
    open_error: impl FnOnce(rusqlite::Error) -> ReportError,
) -> Result<Connection, ReportError> {
    check_db_path(path, redirect_code)?;
    Connection::open_with_flags(path, OpenFlags::default() | OpenFlags::SQLITE_OPEN_NOFOLLOW)
        .map_err(open_error)
}

/// Only for optional maintenance. A busy commit can be deferred after a confirmed rollback.
pub(crate) fn commit_or_defer_busy(tx: Transaction<'_>) -> rusqlite::Result<bool> {
    let Err(error) = tx.execute_batch("COMMIT") else {
        return Ok(true);
    };
    if error
        .sqlite_error()
        .is_some_and(|e| e.extended_code == rusqlite::ffi::SQLITE_BUSY)
        && !tx.is_autocommit()
    {
        tx.execute_batch("ROLLBACK")?;
        if tx.is_autocommit() {
            return Ok(false);
        }
    }
    Err(error)
}

fn integrity_result(connection: &Connection) -> rusqlite::Result<bool> {
    connection.query_row("PRAGMA quick_check(1)", [], |row| {
        Ok(row.get::<_, String>(0)? == "ok")
    })
}

pub fn quick_check(connection: &Connection) -> bool {
    integrity_result(connection).unwrap_or(false)
}

pub enum QuickCheckOutcome {
    Ok,
    Deferred,
    Failed,
}

pub fn quick_check_yielding(
    connection: &Connection,
    database: &Path,
    scope: &str,
) -> QuickCheckOutcome {
    if ReportLock::is_held(database, scope) {
        return QuickCheckOutcome::Deferred;
    }
    let interrupt = connection.get_interrupt_handle();
    let (result, interrupted) = std::thread::scope(|threads| {
        let (done, wait) = channel::<()>();
        let watcher = threads.spawn(move || {
            while wait.recv_timeout(Duration::from_millis(50)) == Err(RecvTimeoutError::Timeout) {
                if ReportLock::is_held(database, scope) {
                    interrupt.interrupt();
                    return true;
                }
            }
            false
        });
        let result = integrity_result(connection);
        drop(done);
        (result, watcher.join().unwrap_or(false))
    });
    match result {
        Ok(true) => QuickCheckOutcome::Ok,
        Err(rusqlite::Error::SqliteFailure(err, _))
            if interrupted && err.code == rusqlite::ErrorCode::OperationInterrupted =>
        {
            QuickCheckOutcome::Deferred
        }
        _ => QuickCheckOutcome::Failed,
    }
}

#[cfg(test)]
mod tests;
