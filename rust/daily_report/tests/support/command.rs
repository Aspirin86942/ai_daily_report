use std::{ffi::OsStr, path::Path, process::Command};

/// 测试子进程只继承启动所需的系统路径。服务配置和合成凭据由用例显式注入。
pub fn isolated(program: impl AsRef<OsStr>, temp: &Path) -> Command {
    let mut child = Command::new(program);
    child.env_clear().env("TEMP", temp).env("TMP", temp);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

        let system = std::env::var_os("SystemRoot").expect("Windows system directory");
        child
            .env("SystemRoot", &system)
            .env("WINDIR", &system)
            .env("PATH", Path::new(&system).join("System32"))
            .creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    child.env("TMPDIR", temp);
    child
}
