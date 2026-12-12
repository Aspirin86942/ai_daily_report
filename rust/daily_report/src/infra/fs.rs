use crate::ReportError;
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

pub use daily_parsers::discovery::strip_verbatim_prefix;

pub fn display_path(path: &Path) -> String {
    strip_verbatim_prefix(&path.to_string_lossy()).into_owned()
}

pub fn normalized_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(display_path(path))
    }
    #[cfg(not(windows))]
    {
        path.to_owned()
    }
}

pub fn is_redirect(info: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        info.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        info.file_type().is_symlink()
    }
}

pub fn reject_redirects(path: &Path, code: &'static str) -> Result<(), ReportError> {
    checked_metadata(path, code).map(drop)
}

pub(crate) fn checked_metadata(
    path: &Path,
    code: &'static str,
) -> Result<Option<fs::Metadata>, ReportError> {
    let mut leaf = None;
    for (level, part) in path.ancestors().enumerate() {
        match fs::symlink_metadata(part) {
            Ok(info) => {
                if is_redirect(&info) {
                    return Err(ReportError::new(code, "路径包含链接或重定向"));
                }
                if level == 0 {
                    leaf = Some(info);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(leaf)
}

pub(crate) fn write_synced(file: &mut File, bytes: &[u8]) -> std::io::Result<()> {
    file.write_all(bytes)?;
    file.sync_all()
}

pub(crate) enum ImmutableInstall {
    Created(File),
    VerifiedExisting(File),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct FileId(u64, u64);

pub(crate) fn immutable_file_info(file: &File) -> std::io::Result<(FileId, u64)> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
        if index == 0 || info.dwVolumeSerialNumber == 0 {
            return Err(std::io::Error::other("无法确认文件身份"));
        }
        Ok((
            FileId(info.dwVolumeSerialNumber.into(), index),
            info.nNumberOfLinks.into(),
        ))
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let info = file.metadata()?;
        Ok((FileId(info.dev(), info.ino()), info.nlink()))
    }
}

pub(crate) fn temporary_file(parent: &Path) -> Result<tempfile::NamedTempFile, ReportError> {
    Ok(tempfile::NamedTempFile::new_in(parent)?)
}

pub(crate) fn pin_file(path: &Path) -> std::io::Result<File> {
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
    }
    options.open(path)
}

pub(crate) fn write_immutable_file(
    path: &Path,
    bytes: &[u8],
    redirect_code: &'static str,
    create_stage: impl FnOnce(&Path) -> Result<tempfile::NamedTempFile, ReportError>,
    verify_existing: impl FnOnce(std::io::Error) -> Result<(), ReportError>,
) -> Result<ImmutableInstall, ReportError> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    reject_redirects(path, redirect_code)?;
    fs::create_dir_all(parent)?;
    reject_redirects(path, redirect_code)?;
    let mut temporary = create_stage(parent)?;
    reject_redirects(temporary.path(), redirect_code)?;
    let pin = pin_file(temporary.path())?;
    if immutable_file_info(&pin)? != (immutable_file_info(temporary.as_file())?.0, 1) {
        temporary.disable_cleanup(true);
        return Err(ReportError::new(redirect_code, "临时文件已被替换或链接"));
    }
    write_synced(temporary.as_file_mut(), bytes)?;
    reject_redirects(path, redirect_code)?;
    let linked = fs::hard_link(temporary.path(), path);
    drop(pin);
    match linked {
        Ok(()) => Ok(ImmutableInstall::Created(temporary.into_file())),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let existing = pin_file(path)?;
            verify_existing(error).map(|()| ImmutableInstall::VerifiedExisting(existing))
        }
        Err(error) => Err(error.into()),
    }
}

pub fn read_bounded_bytes(
    path: &Path,
    limit: u64,
    redirect_code: &'static str,
    limit_code: &'static str,
) -> Result<Vec<u8>, ReportError> {
    reject_redirects(path, redirect_code)?;
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err(ReportError::new(limit_code, "文件超过读取上限"));
    }
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(ReportError::new(limit_code, "文件超过读取上限"));
    }
    Ok(bytes)
}

pub fn write_atomic(
    path: &Path,
    bytes: &[u8],
    redirect_code: &'static str,
    invalid_code: &'static str,
    missing_message: &str,
) -> Result<(), ReportError> {
    if path.file_name().is_none() {
        return Err(ReportError::new(invalid_code, missing_message));
    }
    let parent = path
        .parent()
        .ok_or_else(|| ReportError::new(invalid_code, missing_message))?;
    reject_redirects(path, redirect_code)?;
    fs::create_dir_all(parent)?;
    reject_redirects(path, redirect_code)?;
    let mut file = temporary_file(parent)?;
    write_synced(file.as_file_mut(), bytes)?;
    file.persist(path)
        .map_err(|error| ReportError::from(error.error))?;
    Ok(())
}

pub fn file_sha256(path: &Path, redirect_code: &'static str) -> Result<String, ReportError> {
    reject_redirects(path, redirect_code)?;
    Ok(daily_parsers::reader_sha256(File::open(path)?)?)
}

pub fn optional_file_sha256(
    path: &Path,
    redirect_code: &'static str,
) -> Result<Option<String>, ReportError> {
    reject_redirects(path, redirect_code)?;
    match File::open(path) {
        Ok(file) => Ok(Some(daily_parsers::reader_sha256(file)?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::strip_verbatim_prefix;

    #[test]
    fn bounded_read_handles_the_largest_byte_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("input");
        std::fs::write(&path, b"test").unwrap();
        let read = |bytes| super::read_bounded_bytes(&path, bytes, "REDIRECT", "LIMIT");
        assert_eq!(read(u64::MAX).unwrap(), b"test");
        assert_eq!(read(4).unwrap(), b"test");
        assert_eq!(read(3).unwrap_err().code, "LIMIT");
    }

    #[test]
    fn strip_verbatim_prefix_handles_local_unc_and_plain_paths() {
        assert_eq!(
            strip_verbatim_prefix(r"\\?\C:\work\a.txt"),
            r"C:\work\a.txt"
        );
        assert_eq!(
            strip_verbatim_prefix(r"\\?\UNC\server\share\a.txt"),
            r"\\server\share\a.txt"
        );
        assert_eq!(strip_verbatim_prefix(r"C:\work\a.txt"), r"C:\work\a.txt");
    }
}
