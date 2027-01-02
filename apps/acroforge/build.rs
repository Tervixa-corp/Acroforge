fn main() {
    if !matches!(std::env::var("CARGO_CFG_TARGET_OS").as_deref(), Ok("windows")) {
        return;
    }

    use std::path::PathBuf;
    use std::process::Command;

    let Ok(manifest_dir_raw) = std::env::var("CARGO_MANIFEST_DIR") else {
        println!("cargo:warning=CARGO_MANIFEST_DIR not set; skipping Windows resource embedding");
        return;
    };
    let Ok(out_dir_raw) = std::env::var("OUT_DIR") else {
        println!("cargo:warning=OUT_DIR not set; skipping Windows resource embedding");
        return;
    };

    let manifest_dir = PathBuf::from(manifest_dir_raw);
    let out_dir = PathBuf::from(out_dir_raw);
    let rc_path = manifest_dir.join("acroforge.rc");
    let ico_path = manifest_dir
        .join("..")
        .join("..")
        .join("assets")
        .join("AcroForge.ico");

    println!("cargo:rerun-if-changed={}", rc_path.display());
    println!("cargo:rerun-if-changed={}", ico_path.display());
    println!("cargo:rerun-if-env-changed=WINDRES");
    println!("cargo:rerun-if-env-changed=RC");

    if !rc_path.exists() {
        println!(
            "cargo:warning=Resource script missing at {}; skipping icon & VERSIONINFO embedding",
            rc_path.display()
        );
        return;
    }

    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();

    if target_env == "msvc" {
        let res_file = out_dir.join("acroforge.res");
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(rc_env) = std::env::var_os("RC").filter(|v| !v.is_empty()) {
            candidates.push(PathBuf::from(rc_env));
        }
        candidates.push(PathBuf::from("rc.exe"));
        candidates.extend(find_windows_kit_rc(&target_arch));

        for rc in candidates {
            let output = Command::new(&rc)
                .current_dir(&manifest_dir)
                .args(["/nologo", "/fo"])
                .arg(&res_file)
                .arg("acroforge.rc")
                .output();
            match output {
                Ok(out) if out.status.success() && res_file.exists() => {
                    println!("cargo:rustc-link-arg={}", res_file.display());
                    return;
                }
                Ok(out) => {
                    let msg = String::from_utf8_lossy(&out.stderr);
                    let detail = if msg.trim().is_empty() {
                        String::from_utf8_lossy(&out.stdout).trim().to_string()
                    } else {
                        msg.trim().to_string()
                    };
                    println!("cargo:warning=rc.exe ({}) failed: {detail}", rc.display());
                }
                Err(_) => {}
            }
        }
        println!(
            "cargo:warning=No MSVC rc.exe found (checked RC env var, PATH, and Windows Kits); skipping icon & VERSIONINFO embedding"
        );
        return;
    }

    let res_obj = out_dir.join("acroforge_res.o");
    let mut windres_candidates: Vec<PathBuf> = Vec::new();
    if let Some(wr_env) = std::env::var_os("WINDRES").filter(|v| !v.is_empty()) {
        windres_candidates.push(PathBuf::from(wr_env));
    }
    let arch_windres = match target_arch.as_str() {
        "x86_64" => Some("x86_64-w64-mingw32-windres"),
        "x86" => Some("i686-w64-mingw32-windres"),
        "aarch64" => Some("aarch64-w64-mingw32-windres"),
        _ => None,
    };
    if let Some(prefixed) = arch_windres {
        windres_candidates.push(PathBuf::from(prefixed));
    }
    windres_candidates.push(PathBuf::from("windres"));

    for wr in windres_candidates {
        let output = Command::new(&wr)
            .current_dir(&manifest_dir)
            .args(["--use-temp-file", "-O", "coff", "-i", "acroforge.rc", "-o"])
            .arg(&res_obj)
            .output();
        match output {
            Ok(out) if out.status.success() && res_obj.exists() => {
                println!("cargo:rustc-link-arg={}", res_obj.display());
                return;
            }
            Ok(out) => {
                println!(
                    "cargo:warning=windres ({}) failed: {}",
                    wr.display(),
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            Err(_) => {}
        }
    }

    println!(
        "cargo:warning=No windres found (checked WINDRES env var and PATH); skipping icon & VERSIONINFO embedding"
    );
}

fn find_windows_kit_rc(target_arch: &str) -> Vec<std::path::PathBuf> {
    let sdk_arch = match target_arch {
        "x86_64" => "x64",
        "x86" => "x86",
        "aarch64" => "arm64",
        _ => "x64",
    };
    let mut found: Vec<(Vec<u32>, std::path::PathBuf)> = Vec::new();
    for env_key in ["ProgramFiles(x86)", "ProgramFiles"] {
        let Some(root) = std::env::var_os(env_key) else {
            continue;
        };
        let bin_dir = std::path::Path::new(&root)
            .join("Windows Kits")
            .join("10")
            .join("bin");
        let Ok(entries) = std::fs::read_dir(&bin_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let candidate = entry.path().join(sdk_arch).join("rc.exe");
            if candidate.is_file() {
                let version_key = entry
                    .file_name()
                    .to_string_lossy()
                    .split('.')
                    .filter_map(|part| part.parse::<u32>().ok())
                    .collect::<Vec<_>>();
                found.push((version_key, candidate));
            }
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|(_, path)| path).collect()
}
