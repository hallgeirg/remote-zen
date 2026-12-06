// Links Tailscale's embeddable library (third_party/libtailscale). Build it first:
//   make libtailscale.a                    (macOS)
//   make libtailscale_ios.a                (iPhone/iPad)
//   make libtailscale_ios_sim_arm64.a      (iOS simulator)
fn main() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../third_party/libtailscale");
    let target = std::env::var("TARGET").unwrap();
    let lib = if target == "aarch64-apple-ios-sim" {
        "tailscale_ios_sim_arm64"
    } else if target.contains("apple-ios") {
        "tailscale_ios"
    } else {
        "tailscale"
    };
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
    println!("cargo:rerun-if-changed={}", root.join(format!("lib{lib}.a")).display());
}
