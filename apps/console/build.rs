//! Windows resource embedding for `moralink-console`:
//! - Canonical multi-size brand `.ico` (`assets/moralink.ico`: 16, 24, 32, 48, 64, 256) registered
//!   as resource ID `1` (matching `winit::window::Icon::from_resource(1, None)` in the native GPU viewer).
//! - Application manifest (`1 24`) enabling PerMonitorV2 DPI awareness, Windows 10/11 compatibility,
//!   and `asInvoker` execution level.
//! - Compiles cleanly for both `x86_64-pc-windows-msvc` (`llvm-rc` / `rc` / `llvm-windres`) and
//!   `x86_64-pc-windows-gnu` (`x86_64-w64-mingw32-windres` / `windres` / `llvm-windres`).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../assets/moralink.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set"));
    let src_ico = manifest_dir.join("../../assets/moralink.ico");
    let ico_bytes = fs::read(&src_ico).unwrap_or_else(|e| {
        panic!("failed to read canonical brand icon {}: {e}", src_ico.display())
    });

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR not set"));
    let ico_path = out_dir.join("moralink.ico");
    let manifest_path = out_dir.join("moralink.manifest");
    let rc_path = out_dir.join("moralink.rc");

    fs::write(&ico_path, ico_bytes).expect("failed to write moralink.ico");
    fs::write(&manifest_path, MORALINK_MANIFEST).expect("failed to write moralink.manifest");
    fs::write(
        &rc_path,
        "1 ICON \"moralink.ico\"\r\n1 24 \"moralink.manifest\"\r\n",
    )
    .expect("failed to write moralink.rc");

    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();

    if target_env == "msvc" && env::var_os("CARGO_FEATURE_DESKTOP_WINDOW").is_some() {
        println!("cargo:rustc-link-lib=version");
        println!("cargo:rustc-link-lib=shlwapi");
    }

    if target_env == "msvc" {
        let res_path = out_dir.join("moralink.res");
        if compile_rc_msvc(&out_dir, &res_path) {
            println!("cargo:rustc-link-arg={}", res_path.display());
        } else {
            println!(
                "cargo:warning=could not compile Windows resources (tried llvm-rc, rc, llvm-windres); continuing without embedded icon/manifest"
            );
        }
    } else {
        let obj_path = out_dir.join("moralink.res.o");
        if compile_rc_gnu(&out_dir, &obj_path, &target_arch) {
            println!("cargo:rustc-link-arg={}", obj_path.display());
        } else {
            println!(
                "cargo:warning=could not compile Windows GNU resources (tried windres/llvm-windres); continuing without embedded icon/manifest"
            );
        }
    }
}

fn compile_rc_msvc(out_dir: &Path, res_path: &Path) -> bool {
    let _ = fs::remove_file(res_path);

    let mut llvm_rc_candidates: Vec<String> = Vec::new();
    if let Ok(explicit) = env::var("LLVM_RC") {
        if !explicit.trim().is_empty() {
            llvm_rc_candidates.push(explicit);
        }
    }
    llvm_rc_candidates.extend([
        "llvm-rc".to_string(),
        "llvm-rc-20".to_string(),
        "llvm-rc-19".to_string(),
        "llvm-rc-18".to_string(),
        "llvm-rc-17".to_string(),
    ]);

    for tool in &llvm_rc_candidates {
        if let Ok(status) = Command::new(tool)
            .current_dir(out_dir)
            .args(["/no-preprocess", "/FO", "moralink.res", "moralink.rc"])
            .status()
        {
            if status.success() && is_non_empty_file(res_path) {
                return true;
            }
        }
    }

    for tool in ["rc.exe", "rc"] {
        if let Ok(status) = Command::new(tool)
            .current_dir(out_dir)
            .args(["/nologo", "/fo", "moralink.res", "moralink.rc"])
            .status()
        {
            if status.success() && is_non_empty_file(res_path) {
                return true;
            }
        }
    }

    if let Ok(status) = Command::new("llvm-windres")
        .current_dir(out_dir)
        .args([
            "--input-format=rc",
            "--output-format=res",
            "-i",
            "moralink.rc",
            "-o",
            "moralink.res",
        ])
        .status()
    {
        if status.success() && is_non_empty_file(res_path) {
            return true;
        }
    }

    false
}

fn compile_rc_gnu(out_dir: &Path, obj_path: &Path, target_arch: &str) -> bool {
    let _ = fs::remove_file(obj_path);

    let mut candidates: Vec<&str> = Vec::new();
    match target_arch {
        "aarch64" => candidates.push("aarch64-w64-mingw32-windres"),
        "x86" => candidates.push("i686-w64-mingw32-windres"),
        _ => candidates.push("x86_64-w64-mingw32-windres"),
    }
    candidates.extend(["windres", "llvm-windres"]);

    for tool in candidates {
        let mut cmd = Command::new(tool);
        cmd.current_dir(out_dir);
        if tool == "llvm-windres" {
            let target_fmt = match target_arch {
                "x86" => "pe-i386",
                _ => "pe-x86-64",
            };
            cmd.args([
                "-F",
                target_fmt,
                "--input-format=rc",
                "--output-format=coff",
                "-i",
                "moralink.rc",
                "-o",
                "moralink.res.o",
            ]);
        } else {
            cmd.args(["-O", "coff", "-i", "moralink.rc", "-o", "moralink.res.o"]);
        }
        if let Ok(status) = cmd.status() {
            if status.success() && is_non_empty_file(obj_path) {
                return true;
            }
        }
    }

    false
}

fn is_non_empty_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

const MORALINK_MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity
      version="1.0.0.0"
      processorArchitecture="*"
      name="ai.astmora.moralink"
      type="win32"/>
  <description>MoraLink Unified Desktop Client</description>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <!-- Windows 10 and Windows 11 -->
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
      <!-- Windows 8.1 -->
      <supportedOS Id="{1f676c76-80e1-4239-95bb-83d0f6d0da78}"/>
      <!-- Windows 8 -->
      <supportedOS Id="{4a2f28e3-53b9-4441-ba9c-d69d4a4a6e38}"/>
      <!-- Windows 7 -->
      <supportedOS Id="{35138b9a-5d96-4fbd-8e2d-a2440225f93a}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/PM</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>
"#;
