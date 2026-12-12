use super::{
    fs::{normalized_path, reject_redirects},
    json::digest,
};
use crate::ReportError;
use std::{
    fs::{File, OpenOptions},
    io::{Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const LOCK_PREFIX: &str = ".report-";
const LOCK_SUFFIX: &str = ".lock";

enum LockMode {
    Shared,
    Exclusive,
}

pub(crate) fn is_lock_filename(name: &str) -> bool {
    name.starts_with(LOCK_PREFIX) && name.ends_with(LOCK_SUFFIX)
}

/// Keep the same filename and first-byte OS lock as the old Python process.
/// A leftover lock file is harmless: the operating system owns the live lock.
pub struct ReportLock {
    file: File,
}

impl ReportLock {
    fn lock_path(
        database: &Path,
        scope: &str,
        create_parent: bool,
    ) -> Result<Option<PathBuf>, ReportError> {
        let database = std::path::absolute(database)?;
        reject_redirects(&database, "REPORT_PATH_REDIRECTED")?;
        let Some(parent_dir) = database.parent() else {
            return Ok(None);
        };
        let Some(file_name) = database.file_name() else {
            return Ok(None);
        };
        if create_parent {
            std::fs::create_dir_all(parent_dir)?;
        } else if !parent_dir.is_dir() {
            return Ok(None);
        }
        let parent = std::fs::canonicalize(parent_dir)?;
        let full = parent.join(file_name);
        #[cfg(windows)]
        let mut identity = normalized_path(&full)
            .to_string_lossy()
            .replace('/', "\\")
            .to_lowercase();
        #[cfg(not(windows))]
        let mut identity = full.to_string_lossy().into_owned();
        identity.push('\0');
        identity.push_str(scope);
        let path = parent.join(format!(
            "{LOCK_PREFIX}{}{LOCK_SUFFIX}",
            &digest(identity.as_bytes())[..24]
        ));
        reject_redirects(&path, "REPORT_PATH_REDIRECTED")?;
        Ok(Some(path))
    }

    pub fn is_held(database: &Path, scope: &str) -> bool {
        let Ok(Some(path)) = Self::lock_path(database, scope, false) else {
            return false;
        };
        let Ok(file) = OpenOptions::new().read(true).open(&path) else {
            return false;
        };
        match try_lock(&file, LockMode::Shared) {
            Ok(true) => {
                drop(Self { file });
                false
            }
            Ok(false) => true,
            Err(_) => false,
        }
    }

    pub fn acquire(database: &Path, scope: &str, wait: Duration) -> Result<Self, ReportError> {
        let path = Self::lock_path(database, scope, true)?
            .ok_or_else(|| ReportError::new("REPORT_PATH_INVALID", "报告库路径无效"))?;
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        if file.metadata()?.len() == 0 {
            file.write_all(&[0])?;
            file.flush()?;
        }
        file.seek(SeekFrom::Start(0))?;
        let deadline = Instant::now() + wait;
        loop {
            if try_lock(&file, LockMode::Exclusive)? {
                return Ok(Self { file });
            }
            if Instant::now() >= deadline {
                return Err(ReportError::new(
                    "REPORT_ALREADY_RUNNING",
                    "同一报告库已有运行任务",
                ));
            }
            std::thread::sleep(
                Duration::from_millis(100).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
    }
}

#[cfg(windows)]
fn try_lock(file: &File, mode: LockMode) -> Result<bool, ReportError> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{
        Foundation::{GetLastError, ERROR_LOCK_VIOLATION},
        Storage::FileSystem::{LockFileEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY},
        System::IO::OVERLAPPED,
    };
    let flags = match mode {
        LockMode::Shared => LOCKFILE_FAIL_IMMEDIATELY,
        LockMode::Exclusive => LOCKFILE_FAIL_IMMEDIATELY | LOCKFILE_EXCLUSIVE_LOCK,
    };
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    let result = unsafe { LockFileEx(file.as_raw_handle(), flags, 0, 1, 0, &mut overlapped) };
    if result != 0 {
        return Ok(true);
    }
    let error = unsafe { GetLastError() };
    if error == ERROR_LOCK_VIOLATION {
        Ok(false)
    } else {
        Err(std::io::Error::from_raw_os_error(error as i32).into())
    }
}

#[cfg(not(windows))]
fn try_lock(file: &File, mode: LockMode) -> Result<bool, ReportError> {
    let result = match mode {
        LockMode::Shared => file.try_lock_shared(),
        LockMode::Exclusive => file.try_lock(),
    };
    match result {
        Ok(()) => Ok(true),
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

impl Drop for ReportLock {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::{Storage::FileSystem::UnlockFileEx, System::IO::OVERLAPPED};
            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            unsafe {
                UnlockFileEx(self.file.as_raw_handle(), 0, 1, 0, &mut overlapped);
            }
        }
        #[cfg(not(windows))]
        {
            let _ = self.file.unlock();
        }
    }
}

#[cfg(test)]
mod tests {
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
            .arg(
                "infra::locking::tests::a_shared_probe_coexists_with_readers_but_excludes_a_writer",
            )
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
}
