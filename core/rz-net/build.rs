// Links Tailscale's embeddable library (third_party/libtailscale, built with
// `make libtailscale.a`, or `make libtailscale_ios.a` for iOS).
fn main() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../third_party/libtailscale");
    let target = std::env::var("TARGET").unwrap();
    let lib = if target.contains("apple-ios") && !target.contains("sim") { "tailscale_ios" } else { "tailscale" };
    println!("cargo:rustc-link-search=native={}", root.display());
    println!("cargo:rustc-link-lib=static={lib}");
    for fw in ["CoreFoundation", "Security", "SystemConfiguration", "IOKit"] {
        if fw == "IOKit" && target.contains("ios") { continue; }
        println!("cargo:rustc-link-lib=framework={fw}");
    }
    println!("cargo:rustc-link-lib=resolv");
    println!("cargo:rerun-if-changed={}", root.join(format!("lib{lib}.a")).display());
}
