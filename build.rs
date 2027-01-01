fn main() {
    println!("cargo:rerun-if-changed=vendor/adlx");
    println!("cargo:rerun-if-changed=src/board.cpp");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        cc::Build::new()
            .cpp(true)
            .include("vendor/adlx")
            .warnings(false)
            .flag_if_supported("/std:c++17")
            .flag_if_supported("/EHsc")
            .files([
                "vendor/adlx/SDK/ADLXHelper/Windows/Cpp/ADLXHelper.cpp",
                "vendor/adlx/SDK/Platform/Windows/WinAPIs.cpp",
                "src/board.cpp",
            ])
            .compile("nfm_board");
    }
    println!("cargo:rerun-if-changed=vendor/yespower");
    let mut base = cc::Build::new();
    base.include("vendor/yespower").flag_if_supported("/std:c11").opt_level(3);
    let x64 = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap() == "x86_64";
    if x64 {
        base.define("NFM_HAS_AVX2", None);
    }
    base.files(["vendor/yespower/yespower-opt.c", "vendor/yespower/sha256.c", "vendor/yespower/nfm.c"])
        .compile("nfm_yespower");
    if x64 {
        let mut fast = cc::Build::new();
        let msvc = fast.get_compiler().is_like_msvc();
        fast.files(["vendor/yespower/mix-avx2.c", "vendor/yespower/mix-xy.c", "vendor/yespower/mix-zen3.c", "vendor/yespower/mix-zen3-xy.c"])
            .flag_if_supported("/std:c11")
            .flag(if msvc { "/arch:AVX2" } else { "-mavx2" })
            .opt_level(3)
            .compile("nfm_avx2");
    }
}
