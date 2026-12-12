//! Source identity from the file handle used for reading.
use crate::settings::SourceGuardKind;
use std::fs::File;
#[cfg(windows)]
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    FileBasicInfo, FileIdInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
    BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FILE_ID_INFO,
};

#[cfg(windows)]
pub fn windows_file_summary(file: &File) -> std::io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut summary = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut summary) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(summary)
}

#[cfg(windows)]
pub fn windows_id_and_times(file: BorrowedHandle<'_>) -> Option<(FILE_ID_INFO, FILE_BASIC_INFO)> {
    use std::mem::size_of_val;
    let mut id = FILE_ID_INFO::default();
    let mut basic = FILE_BASIC_INFO::default();
    let handle = file.as_raw_handle();
    // The file owns the live handle and each output has the Win32 layout for its query.
    let known = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            (&raw mut id).cast(),
            size_of_val(&id) as u32,
        ) != 0
            && GetFileInformationByHandleEx(
                handle,
                FileBasicInfo,
                (&raw mut basic).cast(),
                size_of_val(&basic) as u32,
            ) != 0
    };
    known.then_some((id, basic))
}

#[cfg(windows)]
pub fn file_identity_sha256(file: &File) -> Option<(SourceGuardKind, String)> {
    let summary = windows_file_summary(file).ok()?;
    let (id, basic) = windows_id_and_times(file.as_handle())?;
    let identifier = id.FileId.Identifier;
    if summary.dwVolumeSerialNumber == 0
        || identifier == [0; 16]
        || basic.LastWriteTime <= 0
        || basic.ChangeTime <= 0
    {
        return None;
    }
    let size = (u64::from(summary.nFileSizeHigh) << 32) | u64::from(summary.nFileSizeLow);
    Some(metadata_guard(
        SourceGuardKind::WindowsFileIdChangeTimeV1,
        &[
            &summary.dwVolumeSerialNumber.to_le_bytes(),
            &identifier,
            &size.to_le_bytes(),
            &basic.LastWriteTime.to_le_bytes(),
            &basic.ChangeTime.to_le_bytes(),
        ],
    ))
}

#[cfg(unix)]
pub fn file_identity_sha256(file: &File) -> Option<(SourceGuardKind, String)> {
    use std::os::unix::fs::MetadataExt;

    let metadata = file.metadata().ok()?;
    let mtime = u128::try_from(metadata.mtime()).ok()? * 1_000_000_000
        + u128::try_from(metadata.mtime_nsec()).ok()?;
    let ctime = u128::try_from(metadata.ctime()).ok()? * 1_000_000_000
        + u128::try_from(metadata.ctime_nsec()).ok()?;
    if metadata.dev() == 0 || metadata.ino() == 0 || mtime == 0 || ctime == 0 {
        return None;
    }
    Some(metadata_guard(
        SourceGuardKind::UnixInodeCtimeV1,
        &[
            &metadata.dev().to_le_bytes(),
            &metadata.ino().to_le_bytes(),
            &metadata.size().to_le_bytes(),
            &mtime.to_le_bytes(),
            &ctime.to_le_bytes(),
        ],
    ))
}

#[cfg(not(any(unix, windows)))]
pub fn file_identity_sha256(_: &File) -> Option<(SourceGuardKind, String)> {
    None
}

#[cfg(any(unix, windows))]
fn metadata_guard(kind: SourceGuardKind, fields: &[&[u8]]) -> (SourceGuardKind, String) {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"source-guard-v2\0");
    for field in fields {
        hasher.update(field);
    }
    (kind, crate::hex(&hasher.finalize()))
}
