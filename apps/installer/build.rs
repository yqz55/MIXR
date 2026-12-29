#[path = "../../build-support/resources.rs"]
mod resources;
fn main() {
    resources::embed("MIXR-Setup.exe", "MIXR 安装程序");
    println!("cargo:rerun-if-env-changed=MIXR_PACKAGE_MANIFEST");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'"
        );
        if std::env::var("PROFILE").as_deref() == Ok("release")
            || std::env::var_os("MIXR_PACKAGE_MANIFEST").is_some()
        {
            println!(
                "cargo:rustc-link-arg=/MANIFESTUAC:level='requireAdministrator' uiAccess='false'"
            );
        }
    }
}
