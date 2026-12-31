fn main() {
    #[cfg(target_os = "windows")]
    {
        use std::path::PathBuf;
        use std::process::Command;

        let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set"));
        let rc_path = manifest_dir.join("acroforge.rc");
        let ico_path = manifest_dir.join("..").join("..").join("assets").join("AcroForge.ico");

        println!("cargo:rerun-if-changed={}", rc_path.display());
        println!("cargo:rerun-if-changed={}", ico_path.display());

        let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR not set"));
        let res_obj = out_dir.join("acroforge_res.o");

        let windres_candidates = [
            r"C:\Users\Remya\w64devkit\bin\windres.exe",
            "x86_64-w64-mingw32-windres",
            "windres",
        ];

        for wr in windres_candidates {
            let output = Command::new(wr)
                .current_dir(&manifest_dir)
                .args(["--use-temp-file", "-O", "coff", "-i", "acroforge.rc", "-o"])
                .arg(&res_obj)
                .output();
            if let Ok(out) = output {
                if out.status.success() && res_obj.exists() {
                    println!("cargo:rustc-link-arg={}", res_obj.display());
                    return;
                }
                println!(
                    "cargo:warning=windres ({wr}) failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
        }
        panic!("Failed to embed Windows icon & VERSIONINFO via windres");
    }
}
