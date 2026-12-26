use std::path::Path;

/// 只在调用方的临时目录里创建目录联接。准备失败必须终止测试，以免漏掉路径保护断言。
pub fn link_directory(target: &Path, link: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let output = std::process::Command::new("cmd")
            .creation_flags(CREATE_NO_WINDOW)
            .args(["/D", "/C", "mklink", "/J"])
            // mklink 会把路径内的正斜杠解析成命令选项，按组件重建系统路径并保留原始字符。
            .arg(link.components().collect::<std::path::PathBuf>())
            .arg(target.components().collect::<std::path::PathBuf>())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "junction creation failed: {output:?}"
        );
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    assert_eq!(link.canonicalize().unwrap(), target.canonicalize().unwrap());
}

/// 保留符号链接覆盖。Windows 未授予创建权限时用真实目录联接继续执行相同的路径断言。
pub fn symlink_directory(target: &Path, link: &Path) {
    #[cfg(windows)]
    if let Err(error) = std::os::windows::fs::symlink_dir(target, link) {
        assert_eq!(error.raw_os_error(), Some(1314), "{error}");
        link_directory(target, link);
    }
    #[cfg(unix)]
    link_directory(target, link);
}

/// 验证文件名处的重定向保护。缺少文件符号链接权限时，仅在临时目标旁创建空目录作联接目标。
pub fn check_file_redirect(target: &Path, link: &Path, check: impl FnOnce()) {
    let original = std::fs::read(target).unwrap();
    #[cfg(windows)]
    let junction = if let Err(error) = std::os::windows::fs::symlink_file(target, link) {
        assert_eq!(error.raw_os_error(), Some(1314), "{error}");
        let directory = target.with_extension("junction-target");
        std::fs::create_dir(&directory).unwrap();
        link_directory(&directory, link);
        Some(directory)
    } else {
        None
    };
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    check();
    assert_eq!(std::fs::read(target).unwrap(), original);
    #[cfg(windows)]
    if let Some(directory) = junction {
        assert!(std::fs::read_dir(directory).unwrap().next().is_none());
    }
}
