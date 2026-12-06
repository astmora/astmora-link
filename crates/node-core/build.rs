fn main() {
    if std::env::var_os("CARGO_FEATURE_WEB_CONSOLE").is_some() {
        println!("cargo:rerun-if-changed=../../web/dist");
        println!("cargo:rerun-if-changed=../../web/dist/index.html");
        println!("cargo:rerun-if-changed=../../web/dist/assets");
        println!("cargo:rerun-if-changed=../../web/dist/favicon.svg");
        println!("cargo:rerun-if-changed=../../web/dist/favicon.ico");
        println!("cargo:rerun-if-changed=../../web/dist/manifest.webmanifest");
    }
}
