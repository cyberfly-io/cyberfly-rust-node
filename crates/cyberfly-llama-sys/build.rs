//! Build script for `cyberfly-llama-sys` pinned to `ggml-org/llama.cpp`
//! commit `75d911fff3e880fda4d5eadb3bba22bcebbb7293`.
//!
//! Lookup order:
//! 1. `LLAMA_LIB_DIR` (pre-built `libllama`/`llama.lib` + `mtmd` directory)
//! 2. `LLAMA_CPP_DIR` (upstream source checkout; builds via CMake with CPU or CUDA/Vulkan profile)

use std::env;
use std::path::PathBuf;
use std::process::Command;

pub const PINNED_LLAMA_COMMIT: &str = "75d911fff3e880fda4d5eadb3bba22bcebbb7293";

fn main() {
    println!("cargo:rerun-if-env-changed=LLAMA_LIB_DIR");
    println!("cargo:rerun-if-env-changed=LLAMA_CPP_DIR");
    println!("cargo:rerun-if-env-changed=CYBERFLY_LLAMA_STATIC");
    println!("cargo:rerun-if-env-changed=CYBERFLY_LLAMA_GNU_OPENMP");
    println!("cargo:rustc-env=CYBERFLY_LLAMA_PINNED_COMMIT={}", PINNED_LLAMA_COMMIT);

    if let Ok(lib_dir) = env::var("LLAMA_LIB_DIR") {
        let dir = PathBuf::from(&lib_dir);
        if !dir.exists() {
            panic!("LLAMA_LIB_DIR does not exist: {}", dir.display());
        }
        println!("cargo:rustc-link-search=native={}", dir.display());
        emit_link_libs();
        return;
    }

    if let Ok(src_dir) = env::var("LLAMA_CPP_DIR") {
        let src = PathBuf::from(&src_dir);
        if !src.join("CMakeLists.txt").is_file() {
            panic!("LLAMA_CPP_DIR invalid (missing CMakeLists.txt): {}", src.display());
        }
        let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR missing"));
        let build_dir = out_dir.join("llama-build");
        let install_dir = out_dir.join("llama-install");

        let mut cfg = Command::new("cmake");
        cfg.arg("-S")
            .arg(&src)
            .arg("-B")
            .arg(&build_dir)
            .arg(format!("-DCMAKE_INSTALL_PREFIX={}", install_dir.display()))
            .arg("-DCMAKE_BUILD_TYPE=Release")
            .arg("-DBUILD_SHARED_LIBS=OFF")
            .arg("-DGGML_NATIVE=OFF")
            .arg("-DGGML_OPENMP=OFF")
            .arg("-DLLAMA_BUILD_TESTS=OFF")
            .arg("-DLLAMA_BUILD_EXAMPLES=OFF")
            .arg("-DLLAMA_BUILD_SERVER=OFF")
            .arg("-DLLAMA_BUILD_TOOLS=ON");

        if cfg!(feature = "cuda") {
            cfg.arg("-DGGML_CUDA=ON");
        }
        if cfg!(feature = "vulkan") {
            cfg.arg("-DGGML_VULKAN=ON");
        }

        let status = cfg.status().expect("Failed to invoke cmake for llama.cpp");
        if !status.success() {
            panic!("CMake configure failed for llama.cpp at {}", src.display());
        }

        let build_status = Command::new("cmake")
            .arg("--build")
            .arg(&build_dir)
            .arg("--config")
            .arg("Release")
            .arg("--target")
            .arg("llama")
            .arg("mtmd")
            .arg("--parallel")
            .arg(env::var("NUM_JOBS").unwrap_or_else(|_| "2".into()))
            .status()
            .expect("Failed to build llama.cpp");
        if !build_status.success() {
            panic!("CMake build failed for llama.cpp");
        }

        for candidate in [
            build_dir.join("src"),
            build_dir.join("src").join("Release"),
            build_dir.join("ggml").join("src"),
            build_dir.join("ggml").join("src").join("Release"),
            build_dir.join("tools").join("mtmd"),
            build_dir.join("tools").join("mtmd").join("Release"),
            build_dir.join("bin").join("Release"),
            build_dir.join("bin"),
        ] {
            if candidate.exists() {
                println!("cargo:rustc-link-search=native={}", candidate.display());
            }
        }
        emit_link_libs();
        return;
    }

    // Fallback: rely on system library search path if user links system libllama
    emit_link_libs();
}

fn emit_link_libs() {
    let static_mode = env::var("CYBERFLY_LLAMA_STATIC")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    if static_mode {
        println!("cargo:rustc-link-lib=static=llama");
        println!("cargo:rustc-link-lib=static=ggml");
        println!("cargo:rustc-link-lib=static=ggml-base");
        println!("cargo:rustc-link-lib=static=ggml-cpu");
        println!("cargo:rustc-link-lib=static=mtmd");
    } else {
        println!("cargo:rustc-link-lib=llama");
        println!("cargo:rustc-link-lib=mtmd");
    }
    if cfg!(target_os = "linux") {
        if static_mode && env::var_os("CYBERFLY_LLAMA_GNU_OPENMP").is_some() {
            println!("cargo:rustc-link-lib=gomp");
        }
        println!("cargo:rustc-link-lib=stdc++");
    } else if cfg!(target_os = "macos") {
        println!("cargo:rustc-link-lib=c++");
    }
}
