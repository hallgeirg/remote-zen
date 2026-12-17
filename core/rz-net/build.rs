// Links Tailscale's embeddable library (third_party/libtailscale). Build it first:
//   make libtailscale.a                    (macOS, or Linux)
//   make libtailscale_ios.a                (iPhone/iPad)
//   make libtailscale_ios_sim_arm64.a      (iOS simulator)
// scripts/build-core.sh builds the Mac's for each processor and sets RZ_TAILSCALE_MACOS
// (the oldest macOS it's built for); without it, plain libtailscale.a is used.
//
// Other targets (Linux, for tests and CI) link plain libtailscale.a when it has been
// built, without Apple's frameworks. When it hasn't, the crate is built with
// `rz_no_tailscale`: it compiles and its tests run, and a node fails with a reason.
fn main() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../third_party/libtailscale");
    let target = std::env::var("TARGET").unwrap();
    let apple = std::env::var("CARGO_CFG_TARGET_VENDOR").is_ok_and(|v| v == "apple");
    println!("cargo::rustc-check-cfg=cfg(rz_no_tailscale)");
    println!("cargo:rerun-if-env-changed=RZ_TAILSCALE_MACOS");
    let mac_lib;
    let lib = if target == "aarch64-apple-ios-sim" {
        "tailscale_ios_sim_arm64"
    } else if target.contains("apple-ios") {
        "tailscale_ios"
    } else if let (true, Ok(min)) = (apple, std::env::var("RZ_TAILSCALE_MACOS")) {
        let arch = if target.starts_with("x86_64") { "x86_64" } else { "arm64" };
        mac_lib = format!("tailscale_macos{min}_{arch}");
        mac_lib.as_str()
    } else {
        "tailscale"
    };
    let archive = root.join(format!("lib{lib}.a"));
    println!("cargo:rerun-if-changed={}", archive.display());
    if !apple {
        if !archive.exists() {
            println!("cargo:rustc-cfg=rz_no_tailscale");
            return;
        }
        println!("cargo:rustc-link-search=native={}", root.display());
        println!("cargo:rustc-link-lib=static={lib}");
        return;
    }
    println!("cargo:rustc-link-search=native={}", root.display());
    println!("cargo:rustc-link-lib=static={lib}");
    let mut fws = vec!["CoreFoundation", "Security", "SystemConfiguration"];
    if !target.contains("ios") {
        fws.push("IOKit");
    }
    for fw in fws {
        println!("cargo:rustc-link-lib=framework={fw}");
    }
    println!("cargo:rustc-link-lib=resolv");
}
