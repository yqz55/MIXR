use std::{
    env, fs,
    path::{Path, PathBuf},
};

fn copy_if_changed(src: &Path, dst: &Path) {
    let dll = fs::read(src).expect("missing FFmpeg runtime; see tools/ffmpeg");
    if fs::read(dst).as_deref().ok() != Some(dll.as_slice()) {
        fs::write(dst, dll).expect("cannot stage MIXR.Codecs.dll; close the running build");
    }
}

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let sdk = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../vendor/ffmpeg");
    let dll = sdk.join("MIXR.Codecs.dll");
    println!("cargo:rerun-if-changed={}", dll.display());
    println!(
        "cargo:rerun-if-changed={}",
        sdk.join("MIXRCodecs.lib").display()
    );
    println!("cargo:rustc-link-search=native={}", sdk.display());
    // Cargo does not stage non-Rust dependencies for local executables.
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let profile = out.ancestors().nth(3).unwrap();
    fs::create_dir_all(profile.join("deps")).unwrap();
    copy_if_changed(&dll, &profile.join("MIXR.Codecs.dll"));
    copy_if_changed(&dll, &profile.join("deps/MIXR.Codecs.dll"));
}
