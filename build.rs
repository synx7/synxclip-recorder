fn main() {
    println!("cargo:rerun-if-changed=assets/brand/synxclip.ico");
    println!("cargo:rerun-if-changed=assets/icon.rc");
    let output = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("icon.res");
    let target = std::env::var("TARGET").unwrap();
    let mut rc = cc::windows_registry::find(&target, "rc.exe")
        .unwrap_or_else(|| std::process::Command::new("rc.exe"));
    let status = rc
        .args(["/nologo", "/fo"])
        .arg(&output)
        .arg("assets/icon.rc")
        .status()
        .expect("Windows SDK rc.exe required");
    assert!(status.success());
    println!("cargo:rustc-link-arg-bins={}", output.display());
    println!("cargo:rerun-if-changed=native");
    cc::Build::new()
        .cpp(true)
        .std("c++20")
        .flag("/EHsc")
        .flag("/bigobj")
        .flag("/utf-8")
        .files([
            "native/video.cpp",
            "native/signature.cpp",
            "native/audio.cpp",
            "native/preferences.cpp",
            "native/media.cpp",
        ])
        .compile("capture");
    for lib in [
        "bcrypt",
        "windowsapp",
        "windowscodecs",
        "d3d11",
        "dxgi",
        "mfplat",
        "mfreadwrite",
        "mf",
        "mfuuid",
        "ole32",
        "oleaut32",
        "mmdevapi",
        "user32",
        "advapi32",
        "shell32",
        "strmiids",
        "uuid",
    ] {
        println!("cargo:rustc-link-lib={lib}");
    }
}
