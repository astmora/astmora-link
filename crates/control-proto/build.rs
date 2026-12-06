fn main() {
    println!("cargo:rerun-if-env-changed=MORALINK_VERSION_CODE");
    println!("cargo:rerun-if-env-changed=MORALINK_VERSION_NAME");
    println!("cargo:rerun-if-env-changed=MORALINK_RELEASES_URL");
    println!("cargo:rerun-if-env-changed=MORALINK_RELEASES_PUBKEY");
}
