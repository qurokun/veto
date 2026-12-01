use std::path::PathBuf;

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-env-changed=VETO_TRAFFICMONITOR_SDK");
    let sdk = std::env::var_os("VETO_TRAFFICMONITOR_SDK")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("../target/taskbar-trial"));
    let header = sdk.join("PluginInterface.h");
    assert!(
        header.is_file(),
        "See taskbar/README.md for the TrafficMonitor SDK header"
    );
    println!("cargo:rerun-if-changed={}", header.display());
    println!("cargo:rerun-if-changed=plugin.cpp");
    println!("cargo:rustc-link-lib=gdiplus");
    println!("cargo:rustc-link-lib=shlwapi");
    println!("cargo:rustc-link-lib=comctl32");
    cc::Build::new()
        .cpp(true)
        .flag("/std:c++17")
        .flag("/utf-8")
        .flag("/EHsc")
        .include(sdk)
        .file("plugin.cpp")
        .compile("veto_badge");
}
