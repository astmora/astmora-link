fn main() {
    println!("cargo:rerun-if-changed=src/drm_kms_shim.c");
    println!("cargo:rerun-if-changed=src/pipewire_shim.c");

    let mut drm_va_includes = Vec::new();
    for lib in ["libdrm", "libva", "libva-drm"] {
        let pc = pkg_config::Config::new()
            .probe(lib)
            .unwrap_or_else(|e| panic!("需要系统 {lib} 开发库: {e}"));
        drm_va_includes.extend(pc.include_paths);
    }

    let mut drm_build = cc::Build::new();
    for inc in &drm_va_includes {
        drm_build.include(inc);
    }
    drm_build.file("src/drm_kms_shim.c").compile("mlc_drm_kms");

    // PipeWire: only probe headers for dlopen()-based runtime loading; never link -lpipewire-0.3.
    let mut pw_build = cc::Build::new();
    if let Ok(pw) = pkg_config::Config::new()
        .cargo_metadata(false)
        .probe("libpipewire-0.3")
    {
        for inc in &pw.include_paths {
            pw_build.include(inc);
        }
        pw_build.define("MLC_HAS_PIPEWIRE_HEADERS", "1");
    } else {
        pw_build.define("MLC_HAS_PIPEWIRE_HEADERS", "0");
    }
    pw_build.file("src/pipewire_shim.c").compile("mlc_pipewire");
    println!("cargo:rustc-link-lib=dylib=dl");
}
