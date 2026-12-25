//! Read only admitted Windows cloud files through the existing sync provider.
use super::{
    access::{inspect, EntryAccess},
    bootstrap_file_identity_from_text, contract_path_string, source_version_from_metadata,
    windows_id_and_times, DiscoveredFileOut,
};
use std::{
    fs::{self, File},
    io::{self, Read},
    os::windows::{fs::OpenOptionsExt, io::AsHandle},
    path::Path,
    time::Instant,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_OPEN_NO_RECALL, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
    FILE_SHARE_WRITE,
};

fn check_time(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "cloud read deadline exceeded",
        ));
    }
    Ok(())
}

fn identity(handle: &File) -> io::Result<(u64, [u8; 16])> {
    let (id, _) = windows_id_and_times(handle.as_handle())
        .ok_or_else(|| io::Error::other("cloud file identity unavailable"))?;
    if id.FileId.Identifier == [0; 16] {
        return Err(io::Error::other("cloud file identity missing"));
    }
    Ok((id.VolumeSerialNumber, id.FileId.Identifier))
}

impl DiscoveredFileOut {
    /// Returns false only when a required download would exceed the attempt quota.
    /// Call only after size, type and candidate quota checks, never for cache validation.
    pub fn recall_if_needed(
        &self,
        root: &Path,
        deadline: Instant,
        attempts_left: &mut usize,
    ) -> io::Result<bool> {
        let path = Path::new(&self.path);
        check_time(deadline)?;
        let changed = || io::Error::new(io::ErrorKind::InvalidData, "cloud source changed");
        let download = match inspect(path)? {
            EntryAccess::Local => return Ok(true),
            EntryAccess::LocalCloud => false,
            EntryAccess::Link | EntryAccess::UnknownReparse => return Err(changed()),
            EntryAccess::CloudUnavailable if *attempts_left == 0 => return Ok(false),
            EntryAccess::CloudUnavailable => {
                *attempts_left -= 1;
                true
            }
        };
        // 先以不跟随重解析点的元数据句柄复核文件。下载会改变 ChangeTime，
        // 所以用卷号和文件 ID 绑定两次打开，下载结束后才构造解析缓存身份。
        let anchor = File::options()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let meta = anchor.metadata()?;
        if !meta.is_file()
            || meta.len() != self.size_bytes
            || source_version_from_metadata(&meta)? != self.source_version
        {
            return Err(changed());
        }
        let expected = identity(&anchor)?;
        let resolved = fs::canonicalize(path)?;
        if !resolved.starts_with(root)
            || bootstrap_file_identity_from_text(&contract_path_string(&resolved))
                != self.file_identity
            // 同步客户端可能恰好已取回同一个文件，仍须核对两次打开的文件身份。
            || matches!(inspect(path)?, EntryAccess::Link | EntryAccess::UnknownReparse)
        {
            return Err(changed());
        }
        check_time(deadline)?;
        // 已固定的云文件在首次打开数据流时也可能更新 ChangeTime。先读一个字节，
        // 再由扫描器建立版本保护，仍拒绝大小、修改时间和文件身份不一致的来源。
        let mut stream = File::options()
            .read(true)
            .custom_flags(if download {
                0
            } else {
                FILE_FLAG_OPEN_NO_RECALL
            })
            .open(&resolved)?;
        if identity(&stream)? != expected {
            return Err(changed());
        }
        // 顺序读取让系统同步客户端按需取回内容。不会固定文件或改变目录同步策略。
        let mut remaining = if download {
            self.size_bytes
        } else {
            self.size_bytes.min(1)
        };
        let mut buffer = [0u8; 64 * 1024];
        while remaining != 0 {
            check_time(deadline)?;
            let n = remaining.min(buffer.len() as u64) as usize;
            let got = stream.read(&mut buffer[..n])?;
            if got == 0 {
                return Err(changed());
            }
            remaining -= got as u64;
        }
        drop(stream);
        check_time(deadline)?;
        if source_version_from_metadata(&anchor.metadata()?)? != self.source_version {
            return Err(changed());
        }
        if !self.still_at_discovered_path(root) {
            return Err(io::Error::other("cloud file still unavailable after read"));
        }
        Ok(true)
    }
}
