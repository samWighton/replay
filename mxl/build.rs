use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=native");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("native");
    for args in [
        &[
            "-G",
            "Ninja",
            "-DCMAKE_BUILD_TYPE=Release",
            "-S",
            source.to_str().unwrap(),
            "-B",
            ".",
        ][..],
        &["--build", ".", "--target", "replay_bridge", "-j4"],
    ] {
        assert!(
            Command::new("cmake")
                .current_dir(&out)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    println!("cargo:rustc-link-search=native={}", out.display());
    for lib in ["replay_bridge", "mxl", "spdlog", "fmt"] {
        println!("cargo:rustc-link-lib=static={lib}");
    }
    println!("cargo:rustc-link-lib=stdc++");
}
