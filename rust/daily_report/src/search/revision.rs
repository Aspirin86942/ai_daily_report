use super::report_json::{DAILY_PROJECTION, LARGE_DAILY_BYTES};
use crate::store::queries::managed_search_revision;
use rusqlite::Transaction;

pub(super) fn matches(
    snapshot: &Transaction<'_>,
    current: Option<&str>,
    stored: Option<&str>,
    checked: Option<&str>,
) -> bool {
    let (Some(current), Some(stored)) = (current, stored) else {
        return false;
    };
    let large = stored.strip_suffix(DAILY_PROJECTION);
    current == large.unwrap_or(stored)
        && (checked == Some(stored) || has_large_daily(snapshot).ok() == Some(large.is_some()))
}

fn has_large_daily(snapshot: &Transaction<'_>) -> rusqlite::Result<bool> {
    if !snapshot
        .prepare("SELECT 1 FROM pragma_table_info('daily_reports') WHERE name='raw_json'")?
        .exists([])?
    {
        return Ok(false);
    }
    if snapshot.pragma_query_value(None, "encoding", |row| {
        Ok(row.get_ref(0)?.as_str()? == "UTF-8")
    })? {
        return snapshot.query_one(
            "SELECT EXISTS(SELECT 1 FROM daily_reports WHERE octet_length(raw_json)>=?)",
            [LARGE_DAILY_BYTES as i64],
            |row| row.get(0),
        );
    }
    let mut select =
        snapshot.prepare("SELECT raw_json FROM daily_reports WHERE octet_length(raw_json)>=?")?;
    let mut rows = select.query([(LARGE_DAILY_BYTES * 2 / 3) as i64])?;
    while let Some(row) = rows.next()? {
        if row.get_ref(0)?.as_str()?.len() >= LARGE_DAILY_BYTES {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn source_revision(snapshot: &Transaction<'_>) -> Option<String> {
    if let Ok(Some(revision)) = managed_search_revision(snapshot) {
        return Some(revision);
    }
    #[cfg(windows)]
    {
        let mode: String = snapshot
            .query_row("PRAGMA main.journal_mode", [], |r| r.get(0))
            .ok()?;
        if matches!(mode.as_str(), "delete" | "truncate" | "persist") {
            return rollback(snapshot);
        }
    }
    None
}

// Unmarked Windows databases can still prove a rollback-journal snapshot. Use the
// handle that SQLite actually locked, even if the pathname now denotes another file.
// The header change counter is not a commit sequence in WAL mode.
#[cfg(windows)]
fn rollback(snapshot: &Transaction<'_>) -> Option<String> {
    use rusqlite::ffi;
    use std::mem::size_of_val;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::{
        FileBasicInfo, FileIdInfo, GetFileInformationByHandleEx, FILE_BASIC_INFO, FILE_ID_INFO,
    };
    let mut header = [0u8; 100];
    let mut id = FILE_ID_INFO::default();
    let mut basic = FILE_BASIC_INFO::default();
    // Both VFS pointers are borrowed from this live connection, on its owning thread.
    // Never close the OS handle or issue IO outside the established read transaction.
    unsafe {
        let db = snapshot.handle();
        let main = c"main".as_ptr();
        let mut file: *mut ffi::sqlite3_file = std::ptr::null_mut();
        let mut handle: HANDLE = std::ptr::null_mut();
        if ffi::sqlite3_txn_state(db, main) != ffi::SQLITE_TXN_READ
            || ffi::sqlite3_file_control(
                db,
                main,
                ffi::SQLITE_FCNTL_FILE_POINTER,
                (&raw mut file).cast(),
            ) != ffi::SQLITE_OK
            || ffi::sqlite3_file_control(
                db,
                main,
                ffi::SQLITE_FCNTL_WIN32_GET_HANDLE,
                (&raw mut handle).cast(),
            ) != ffi::SQLITE_OK
        {
            return None;
        }
        let read = file.as_ref()?.pMethods.as_ref()?.xRead?;
        if read(file, header.as_mut_ptr().cast(), header.len() as i32, 0) != ffi::SQLITE_OK
            || GetFileInformationByHandleEx(
                handle,
                FileIdInfo,
                (&raw mut id).cast(),
                size_of_val(&id) as u32,
            ) == 0
            || GetFileInformationByHandleEx(
                handle,
                FileBasicInfo,
                (&raw mut basic).cast(),
                size_of_val(&basic) as u32,
            ) == 0
        {
            return None;
        }
    }
    if &header[..16] != b"SQLite format 3\0"
        || header[18..20] != [1, 1]
        || header[24..28] != header[92..96]
        || header[28..32] == [0; 4]
        || id.VolumeSerialNumber == 0
        || id.FileId.Identifier == [0; 16]
        || basic.CreationTime == 0
        || basic.ChangeTime == 0
        || basic.LastWriteTime == 0
    {
        return None;
    }
    Some(format!(
        "rollback:{}:{}:{}:{}:{}:{}",
        id.VolumeSerialNumber,
        daily_parsers::hex(&id.FileId.Identifier),
        basic.CreationTime,
        basic.ChangeTime,
        basic.LastWriteTime,
        crate::infra::json::digest(&header)
    ))
}
