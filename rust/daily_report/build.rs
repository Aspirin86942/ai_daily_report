#[path = "../build_identity.rs"]
mod build_identity;

use build_identity::Input;
use sha2::{Digest, Sha256};
use std::path::PathBuf;

fn main() {
    println!("cargo:rustc-check-cfg=cfg(delay_network_imports)");
    if std::env::var("TARGET").as_deref() == Ok("x86_64-pc-windows-msvc")
        && std::env::var("PROFILE").as_deref() == Ok("release")
    {
        // History queries and local maintenance can start without the Windows network stack.
        println!("cargo:rustc-cfg=delay_network_imports");
        for dll in ["ws2_32.dll", "crypt32.dll", "secur32.dll"] {
            println!("cargo:rustc-link-arg-bin=ai-daily-report=/DELAYLOAD:{dll}");
        }
        println!("cargo:rustc-link-arg-bin=ai-daily-report=delayimp.lib");
    }
    let package = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let root = package.parent().unwrap().parent().unwrap();
    let mut hash = Sha256::new();
    let parser = std::env::var("DEP_DAILY_PARSERS_IDENTITY").expect("paired parser build identity");
    hash.update(parser.as_bytes());
    for name in [
        "rust/Cargo.lock",
        "rust/build_identity.rs",
        "rust/daily_report/Cargo.toml",
        "rust/daily_report/build.rs",
        "rust/daily_report/src",
        "templates",
    ] {
        Input::new(root, name).hash(&mut hash, &[]);
    }
    println!(
        "cargo:rustc-env=AI_DAILY_REPORT_BUILD={}",
        build_identity::finish(hash)
    );
}
