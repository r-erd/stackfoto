use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    build_usb_gap_shim();
    tauri_build::build()
}

fn macos_sysroot() -> Option<String> {
    for (program, args) in [
        ("xcodebuild", &["-sdk", "macosx", "-version", "Path"][..]),
        ("xcrun", &["--sdk", "macosx", "--show-sdk-path"][..]),
    ] {
        if let Ok(out) = Command::new(program).args(args).output() {
            if out.status.success() {
                let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !path.is_empty() && PathBuf::from(&path).is_dir() {
                    return Some(path);
                }
            }
        }
    }
    None
}

fn build_usb_gap_shim() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let source = manifest_dir.join("src/usb_gap.c");
    println!("cargo:rerun-if-changed={}", source.display());
    if !cfg!(target_os = "macos") {
        return;
    }

    let target_dir = manifest_dir.join("target").join("usb-gap");
    fs::create_dir_all(&target_dir).expect("create usb-gap output directory");
    let dylib = target_dir.join("libff680w_usb_gap.dylib");
    let staged = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("libff680w_usb_gap.dylib");
    let arch = match std::env::var("TARGET").unwrap_or_default().as_str() {
        "x86_64-apple-darwin" => "x86_64",
        _ => "arm64",
    };
    let compiler = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    let mut cmd = Command::new(compiler);
    cmd.args(["-dynamiclib", "-fPIC", "-O2", "-Wall", "-Wextra", "-Werror", "-arch", arch]);
    if let Some(sysroot) = macos_sysroot() {
        cmd.arg("-isysroot").arg(sysroot);
    }
    cmd.arg(&source)
        .arg("-Wl,-install_name,@rpath/libff680w_usb_gap.dylib")
        .arg("-Wl,-undefined,dynamic_lookup")
        .arg("-o")
        .arg(&staged);
    let status = cmd.status().expect("run compiler for usb-gap shim");
    assert!(status.success(), "usb-gap shim compilation failed");

    if fs::read(&dylib).ok().as_deref() != fs::read(&staged).ok().as_deref() {
        fs::copy(&staged, &dylib).expect("copy usb-gap shim into target/usb-gap");
    }
    println!("cargo:rustc-env=STACKFOTO_USB_GAP_DYLIB={}", dylib.display());
}
