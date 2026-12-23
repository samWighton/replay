use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=native/proxy.c");
    if env::var_os("CARGO_FEATURE_NATIVE_JPEG").is_none() {
        return;
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let object = out.join("proxy.o");
    for tool in ["CC", "AR"] {
        println!("cargo:rerun-if-env-changed={tool}");
    }
    assert!(
        Command::new(env::var_os("CC").unwrap_or_else(|| "cc".into()))
            .args([
                "-std=c11",
                "-O2",
                "-fPIC",
                "-Wall",
                "-Wextra",
                "-c",
                "native/proxy.c",
                "-o"
            ])
            .arg(&object)
            .status()
            .unwrap()
            .success(),
        "native-jpeg requires libjpeg development headers"
    );
    assert!(
        Command::new(env::var_os("AR").unwrap_or_else(|| "ar".into()))
            .arg("crs")
            .arg(out.join("libreplay_proxy.a"))
            .arg(object)
            .status()
            .unwrap()
            .success()
    );
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=replay_proxy");
    println!("cargo:rustc-link-lib=jpeg");
}
