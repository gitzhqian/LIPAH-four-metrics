use std::{env, path::PathBuf, process::Command};

fn main() {
    if env::var_os("CARGO_FEATURE_ZERO_BACKEND").is_none() {
        return;
    }

    for name in [
        "ZERO_SOURCE_DIR",
        "ZERO_BUILD_DIR",
        "ZERO_BOOST_INCLUDE_DIR",
        "ZERO_BOOST_LIB_DIR",
        "CXX",
        "AR",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    println!("cargo:rerun-if-changed=zero_bridge/libsm_bridge.cpp");

    let source = PathBuf::from(env::var_os("ZERO_SOURCE_DIR").expect("set ZERO_SOURCE_DIR"));
    let build = PathBuf::from(env::var_os("ZERO_BUILD_DIR").expect("set ZERO_BUILD_DIR"));
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let object = out.join("libsm_bridge.o");
    println!("cargo:rerun-if-changed={}", build.join("src/sm/libsm.a").display());
    let archive = out.join("libzero_bridge.a");
    let mut compiler = Command::new(env::var_os("CXX").unwrap_or_else(|| "c++".into()));
    compiler.args([
        "-std=c++14", "-O2", "-fPIC", "-fno-strict-aliasing", "-DNDEBUG", "-DW_DEBUG_LEVEL=0",
        "-DUSE_MMAP", "-include", "memory", "-include", "algorithm",
    ]);
    for base in [&source, &build] {
        for subdir in ["config", "src/common", "src/sm"] {
            compiler.arg("-I").arg(base.join(subdir));
        }
    }
    if let Some(include) = env::var_os("ZERO_BOOST_INCLUDE_DIR") {
        compiler.arg("-isystem").arg(include);
    }
    println!(
        "cargo:rerun-if-changed={}",
        build.join("config/shore-config-env.h").display()
    );
    let page_size_header = source.join("src/sm/zero_page_size.h");
    if page_size_header.is_file() {
        println!("cargo:rerun-if-changed={}", page_size_header.display());
        compiler.arg("-DLIPAH_ZERO_PAGE_SIZE");
    }
    let frame_use_header = source.join("src/sm/zero_frame_use.h");
    if env::var_os("CARGO_FEATURE_PT_PROFILE_EXPAND").is_some() && frame_use_header.is_file() {
        println!("cargo:rerun-if-changed={}", frame_use_header.display());
        compiler.arg("-DLIPAH_ZERO_FRAME_USE");
    }
    let pid_profile_header = source.join("src/sm/zero_pid_profile.h");
    if env::var_os("CARGO_FEATURE_PT_PAGE_ACCESS").is_some() {
        println!("cargo:rerun-if-changed={}", pid_profile_header.display());
        if pid_profile_header.is_file() {
            compiler.arg("-DLIPAH_ZERO_PID_PROFILE");
        }
        let worker_time_header = source.join("src/sm/zero_worker_time.h");
        println!("cargo:rerun-if-changed={}", worker_time_header.display());
        if worker_time_header.is_file() {
            compiler.arg("-DLIPAH_ZERO_WORKER_TIME");
        }
    }
    let compiled = compiler
        .args(["-c", "zero_bridge/libsm_bridge.cpp", "-o"])
        .arg(&object)
        .status()
        .expect("could not execute C++ compiler");
    assert!(compiled.success(), "Zero C++ shim failed to compile");
    let archived = Command::new(env::var_os("AR").unwrap_or_else(|| "ar".into()))
        .arg("crs")
        .arg(&archive)
        .arg(&object)
        .status()
        .expect("could not execute ar");
    assert!(archived.success(), "could not archive Zero C++ shim");

    for (subdir, library) in [("src/sm", "libsm.a"), ("src/common", "libcommon.a")] {
        let path = build.join(subdir);
        assert!(path.join(library).is_file(), "missing Zero archive {library}");
        println!("cargo:rerun-if-changed={}", path.join(library).display());
        println!("cargo:rustc-link-search=native={}", path.display());
    }
    println!("cargo:rustc-link-search=native={}", out.display());
    if let Some(lib) = env::var_os("ZERO_BOOST_LIB_DIR") {
        println!("cargo:rustc-link-search=native={}", PathBuf::from(lib).display());
    }
    for library in ["zero_bridge", "sm", "common"] {
        println!("cargo:rustc-link-lib=static={library}");
    }
    for library in ["boost_program_options", "boost_filesystem", "boost_system", "stdc++", "rt", "pthread"] {
        println!("cargo:rustc-link-lib=dylib={library}");
    }
}
