use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=icons/icon.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let icon_path = manifest_dir.join("icons").join("icon.ico");
    if !icon_path.exists() {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap_or_default());
    let rc_path = out_dir.join("risuko.rc");
    let res_path = out_dir.join("risuko.res");

    let version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_string());
    let (major, minor, patch) = parse_version_triple(&version);
    let escaped_icon = icon_path.to_string_lossy().replace('\\', "\\\\");
    let escaped_ver = version.replace('"', "");

    let rc = format!(
        "#pragma code_page(65001)\n\
         1 ICON \"{escaped_icon}\"\n\
         1 VERSIONINFO\n\
         FILEVERSION {major},{minor},{patch},0\n\
         PRODUCTVERSION {major},{minor},{patch},0\n\
         FILEOS 0x40004\n\
         FILETYPE 0x1\n\
         BEGIN\n\
             BLOCK \"StringFileInfo\"\n\
             BEGIN\n\
                 BLOCK \"040904b0\"\n\
                 BEGIN\n\
                     VALUE \"CompanyName\", \"YueMiyuki\"\n\
                     VALUE \"FileDescription\", \"Risuko\"\n\
                     VALUE \"FileVersion\", \"{escaped_ver}\"\n\
                     VALUE \"InternalName\", \"Risuko\"\n\
                     VALUE \"OriginalFilename\", \"Risuko.exe\"\n\
                     VALUE \"ProductName\", \"Risuko\"\n\
                     VALUE \"ProductVersion\", \"{escaped_ver}\"\n\
                 END\n\
             END\n\
             BLOCK \"VarFileInfo\"\n\
             BEGIN\n\
                 VALUE \"Translation\", 0x0409, 1200\n\
             END\n\
         END\n"
    );

    if let Err(err) = fs::write(&rc_path, rc) {
        println!("cargo:warning=failed to write Windows resource script: {err}");
        return;
    }

    if compile_resource(&rc_path, &res_path) {
        println!("cargo:rustc-link-arg-bin=risuko={}", res_path.display());
    }
}

fn parse_version_triple(version: &str) -> (u16, u16, u16) {
    let core = version.split(['-', '+']).next().unwrap_or(version);
    let mut parts = core.split('.').map(|p| p.parse::<u16>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

fn compile_resource(rc_path: &Path, res_path: &Path) -> bool {
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86") => "x86",
        Ok("aarch64") => "arm64",
        _ => "x64",
    };

    if let Some(rc_exe) = find_rc_exe(arch) {
        let ok = Command::new(rc_exe)
            .arg("/nologo")
            .arg("/fo")
            .arg(res_path)
            .arg(rc_path)
            .status()
            .is_ok_and(|s| s.success());
        if ok && res_path.exists() {
            return true;
        }
    }

    if Command::new("llvm-rc")
        .arg("/fo")
        .arg(res_path)
        .arg(rc_path)
        .status()
        .is_ok_and(|s| s.success())
        && res_path.exists()
    {
        return true;
    }

    println!("cargo:warning=Windows resource compiler (rc.exe/llvm-rc) not found; skipping icon");
    false
}

fn find_rc_exe(arch: &str) -> Option<PathBuf> {
    if Command::new("rc.exe")
        .arg("/?")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok()
    {
        return Some(PathBuf::from("rc.exe"));
    }

    let kits_root = PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut versions: Vec<PathBuf> = fs::read_dir(kits_root)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| p.is_dir())
        .collect();
    versions.sort();
    versions.reverse();
    for dir in versions {
        let candidate = dir.join(arch).join("rc.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}
