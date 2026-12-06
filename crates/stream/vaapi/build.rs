use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=MLV_FFMPEG_PREFIX");
    println!("cargo:rerun-if-changed=src/shim.c");

    let static_prefix = std::env::var_os("MLV_FFMPEG_PREFIX")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty());

    let mut includes = Vec::new();
    let mut static_lib_dir: Option<PathBuf> = None;

    if let Some(prefix) = static_prefix {
        let inc_dir = prefix.join("include");
        let lib_dir = prefix.join("lib");
        assert!(
            inc_dir.is_dir(),
            "MLV_FFMPEG_PREFIX include directory missing: {}",
            inc_dir.display()
        );
        assert!(
            lib_dir.join("libavcodec.a").is_file() && lib_dir.join("libavutil.a").is_file(),
            "MLV_FFMPEG_PREFIX missing libavcodec.a or libavutil.a in {}",
            lib_dir.display()
        );
        includes.push(inc_dir);

        // libva 1.x exports synchronized PRIME_2 surfaces; no CPU transfer involved.
        // Do not emit link flags yet so mlv_shim -> avcodec -> avutil -> va order is preserved.
        let va = pkg_config::Config::new()
            .cargo_metadata(false)
            .atleast_version("1.1")
            .probe("libva")
            .expect("需要 libva 开发库（DMA-BUF surface export）");
        includes.extend(va.include_paths);
        static_lib_dir = Some(lib_dir);
    } else {
        for lib in ["libavcodec", "libavutil"] {
            let pc = pkg_config::Config::new()
                .atleast_version("58")
                .probe(lib)
                .expect("需要系统 ffmpeg 开发库 (libavcodec/libavutil)");
            includes.extend(pc.include_paths);
        }
        // libva 1.x exports synchronized PRIME_2 surfaces; no CPU transfer involved.
        let va = pkg_config::Config::new()
            .atleast_version("1.1")
            .probe("libva")
            .expect("需要 libva 开发库（DMA-BUF surface export）");
        includes.extend(va.include_paths);
    }

    let mut build = cc::Build::new();
    for inc in &includes {
        build.include(inc);
    }
    build.file("src/shim.c").compile("mlv_shim");

    if let Some(lib_dir) = static_lib_dir {
        println!("cargo:rustc-link-search=native={}", lib_dir.display());
        println!("cargo:rustc-link-lib=static=avcodec");
        println!("cargo:rustc-link-lib=static=avutil");
        println!("cargo:rustc-link-lib=dylib=va");
        println!("cargo:rustc-link-lib=dylib=va-drm");
        println!("cargo:rustc-link-lib=dylib=drm");
        println!("cargo:rustc-link-lib=dylib=m");
        println!("cargo:rustc-link-lib=dylib=pthread");
    }
}
