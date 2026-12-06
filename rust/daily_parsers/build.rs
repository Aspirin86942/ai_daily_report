#[path = "../build_identity.rs"]
mod build_identity;

use build_identity::Input;
use sha2::{Digest, Sha256};
use std::{env, path::Path, process::Command};

fn main() {
    let pkg = env::var_os("CARGO_MANIFEST_DIR").unwrap();
    let root = Path::new(&pkg).parent().unwrap();
    build_identity::check_directory(root.parent().unwrap());
    let mut hash = Sha256::new();
    #[derive(serde::Deserialize)]
    struct Inputs {
        sources: Vec<String>,
        #[serde(default)]
        excluded_files: Vec<String>,
    }
    let inputs: Inputs =
        serde_json::from_slice(&Input::new(root, "parser-inputs.json").read_file())
            .expect("decode parser input manifest");
    for input in inputs.sources {
        Input::new(root, &input).hash(&mut hash, &inputs.excluded_files);
    }
    for key in [
        "TARGET",
        "PROFILE",
        "CARGO_CFG_TARGET_FEATURE",
        "CARGO_ENCODED_RUSTFLAGS",
        "CARGO_FEATURE_OCR",
    ] {
        println!("cargo:rerun-if-env-changed={key}");
        hash.update(env::var_os(key).unwrap_or_default().as_encoded_bytes());
        hash.update([0]);
    }
    println!("cargo:rerun-if-env-changed=RUSTC");
    let version = Command::new(env::var_os("RUSTC").unwrap())
        .arg("-vV")
        .output()
        .expect("query compiler identity");
    assert!(version.status.success(), "could not identify rustc");
    hash.update(version.stdout);
    let digest = build_identity::finish(hash);
    println!("cargo:rustc-env=DAILY_PARSER_IDENTITY={digest}");
    println!("cargo::metadata=identity={digest}");
}
