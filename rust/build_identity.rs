use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub fn finish(hash: Sha256) -> String {
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn checked_type(path: &Path) -> fs::FileType {
    let metadata = fs::symlink_metadata(path)
        .unwrap_or_else(|error| panic!("inspect build input {}: {error}", path.display()));
    let kind = metadata.file_type();
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        assert_eq!(
            metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT,
            0,
            "redirected build input: {}",
            path.display()
        );
    }
    assert!(
        !kind.is_symlink(),
        "redirected build input: {}",
        path.display()
    );
    assert!(
        kind.is_file() || kind.is_dir(),
        "expected ordinary file or directory: {}",
        path.display()
    );
    kind
}

fn check_component(name: &str) {
    assert!(
        !matches!(name, "" | "." | "..") && !name.contains(['/', '\\', ':', '\r', '\n']),
        "invalid build input path component: {name:?}"
    );
}

pub fn check_directory(path: &Path) {
    assert!(
        checked_type(path).is_dir(),
        "expected directory: {}",
        path.display()
    );
}

pub struct Input {
    path: PathBuf,
    relative: String,
    kind: fs::FileType,
}

impl Input {
    pub fn new(root: &Path, relative: &str) -> Self {
        let mut path = root.to_owned();
        for name in relative.split('/') {
            check_component(name);
            check_directory(&path);
            path.push(name);
        }
        Self::at(path, relative.to_owned())
    }

    fn at(path: PathBuf, relative: String) -> Self {
        let kind = checked_type(&path);
        Self {
            path,
            relative,
            kind,
        }
    }

    pub fn read_file(&self) -> Vec<u8> {
        assert!(
            self.kind.is_file(),
            "expected ordinary file: {}",
            self.path.display()
        );
        println!("cargo:rerun-if-changed={}", self.path.display());
        fs::read(&self.path)
            .unwrap_or_else(|error| panic!("read build input {}: {error}", self.path.display()))
    }

    pub fn hash(&self, hash: &mut Sha256, excluded_files: &[String]) {
        if self.kind.is_dir() {
            // A directory watch also catches files added after this build.
            println!("cargo:rerun-if-changed={}", self.path.display());
            let mut names: Vec<_> = fs::read_dir(&self.path)
                .unwrap_or_else(|error| {
                    panic!("list build inputs {}: {error}", self.path.display())
                })
                .map(|entry| {
                    entry
                        .expect("read build input entry")
                        .file_name()
                        .into_string()
                        .expect("build input name must be UTF-8")
                })
                .collect();
            names.sort_unstable();
            for name in names {
                check_component(&name);
                Self::at(self.path.join(&name), format!("{}/{name}", self.relative))
                    .hash(hash, excluded_files);
            }
        } else if !excluded_files.contains(&self.relative) {
            let bytes = self.read_file();
            hash.update(self.relative.as_bytes());
            hash.update([0]);
            hash.update((bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        }
    }
}
