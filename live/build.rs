use std::{path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=../native");
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_owned();
    let build = root.join("target/native");
    for args in [
        &[
            "-S",
            "native",
            "-B",
            "target/native",
            "-G",
            "Ninja",
            "-DCMAKE_BUILD_TYPE=Release",
        ][..],
        &["--build", "target/native", "--target", "mxl", "-j4"],
    ] {
        assert!(
            Command::new("cmake")
                .current_dir(&root)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    cc::Build::new()
        .file("../native/bridge.c")
        .include(build.join("_deps/sdk-src/lib/include"))
        .compile("bridge");
    let lib = build.join("_deps/sdk-build/lib");
    println!("cargo:rustc-link-search={}", lib.display());
    println!("cargo:rustc-link-lib=mxl");
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", lib.display());
}
