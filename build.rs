// Force build script rerun
use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::fs;

// vcpkg is pinned to the last revision that ships FFmpeg 8.1.x (libavcodec 62 /
// libavutil 60 / libavformat 62). src/ffi/ffmpeg.rs is a bindgen snapshot of
// exactly those headers; vcpkg moved to FFmpeg 9 (libavcodec 63, libavutil 61)
// on 2026-08-08, a major ABI bump that changes struct layouts the plugin reads
// directly. Bump this together with regenerating src/ffi/ffmpeg.rs.
const VCPKG_COMMIT: &str = "c334a542ca3710a6da2142436ef7020abe022718";

fn bootstrap_vcpkg(vcpkg_dir: &Path, target_os: &str) -> std::process::ExitStatus {
    if target_os == "windows" {
        Command::new("cmd")
            .args(["/C", "bootstrap-vcpkg.bat"])
            .current_dir(vcpkg_dir)
            .status().unwrap()
    } else {
        let sh_status = Command::new("sh")
            .arg("bootstrap-vcpkg.sh")
            .current_dir(vcpkg_dir)
            .status().unwrap();
        if sh_status.success() {
            sh_status
        } else {
            Command::new("bash")
                .arg("bootstrap-vcpkg.sh")
                .current_dir(vcpkg_dir)
                .status().unwrap()
        }
    }
}

fn hack_portfile(vcpkg_dir: &Path) {
    let portfile = vcpkg_dir.join("ports").join("ffmpeg").join("portfile.cmake");
    
    // Always start with a clean portfile from git
    let _ = Command::new("git")
        .args(["checkout", "--", "ports/ffmpeg/portfile.cmake"])
        .current_dir(vcpkg_dir)
        .status();

    let content = fs::read_to_string(&portfile).unwrap();
    
    let minimal_flags = "--disable-everything --enable-decoder=vp8,vp9,av1,libdav1d,libaom_av1,av1_cuvid,av1_qsv,h264,hevc,aac,opus,ac3,eac3,dca,truehd,mp3,mp2,flac,vorbis,pcm_s16le,pcm_s24le,pcm_f32le --enable-hwaccel=h264_d3d11va,h264_d3d11va2,hevc_d3d11va,hevc_d3d11va2,av1_d3d11va,av1_d3d11va2,vp9_d3d11va,vp9_d3d11va2 --enable-encoder=libvpx_vp8,libvpx_vp9,libaom_av1,av1_nvenc,hevc_nvenc,h264_nvenc,av1_amf,hevc_amf,h264_amf,av1_qsv,aac,opus --enable-parser=vp8,vp9,av1,h264,hevc,aac,opus,ac3,dca,mlp,mpegaudio,flac,vorbis --enable-demuxer=matroska,webm,mov,mp4,m4a,3gp,3g2,mj2 --enable-muxer=webm,matroska,mp4,mov,ipod --enable-protocol=file";
    
    let new_content = content.replace(
        "set(OPTIONS \"--enable-pic",
        &format!("set(OPTIONS \"{} --enable-pic", minimal_flags)
    );
    fs::write(&portfile, new_content).unwrap();
}

fn run_command_streaming(cmd_program: &Path, cmd_args: &[&str], current_dir: &Path) -> std::process::ExitStatus {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;

    eprintln!("Running: {} {}", cmd_program.display(), cmd_args.join(" "));

    let mut child = Command::new(cmd_program)
        .args(cmd_args)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .current_dir(current_dir)
        .spawn()
        .expect("Failed to spawn process");

    if let Some(stdout) = child.stdout.take() {
        let reader = BufReader::new(stdout);
        for l in reader.lines().map_while(Result::ok) {
            eprintln!("{l}");
        }
    }

    child.wait().expect("Failed to wait on child process")
}

fn main() {
    // Get target info early
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap();

    // Ensure vcpkg binary cache directory exists if specified
    if let Ok(cache_dir) = env::var("VCPKG_DEFAULT_BINARY_CACHE") {
        let _ = fs::create_dir_all(cache_dir);
    }

    // Auto-detect LLVM / libclang if not explicitly set
    if env::var("LIBCLANG_PATH").is_err() {
        if target_os == "windows" {
            for candidate in &[
                r"C:\Program Files\LLVM\bin",
                r"C:\Program Files (x86)\LLVM\bin",
                r"C:\msys64\clang64\bin",
                r"C:\msys64\mingw64\bin",
            ] {
                let candidate_path = Path::new(candidate);
                if candidate_path.join("libclang.dll").exists() {
                    unsafe {
                        env::set_var("LIBCLANG_PATH", candidate_path);
                    }
                    break;
                }
            }
        } else if target_os == "macos" {
            for candidate in &[
                "/Library/Developer/CommandLineTools/usr/bin",
                "/Applications/Xcode.app/Contents/Developer/Toolchains/XcodeDefault.xctoolchain/usr/bin",
                "/opt/homebrew/opt/llvm/bin",
                "/usr/local/opt/llvm/bin",
                "/usr/bin",
            ] {
                let candidate_path = Path::new(candidate);
                if candidate_path.join("libclang.dylib").exists() || candidate_path.join("libclang.so").exists() {
                    unsafe {
                        env::set_var("LIBCLANG_PATH", candidate_path);
                    }
                    break;
                }
            }
        } else {
            // Linux
            for candidate in &[
                "/usr/lib/llvm-18/bin",
                "/usr/lib/llvm-17/bin",
                "/usr/lib/llvm-16/bin",
                "/usr/lib/llvm-15/bin",
                "/usr/bin",
            ] {
                let candidate_path = Path::new(candidate);
                if candidate_path.join("libclang.so").exists() || candidate_path.join("libclang.so.18").exists() {
                    unsafe {
                        env::set_var("LIBCLANG_PATH", candidate_path);
                    }
                    break;
                }
            }
        }
    }

    println!("cargo:rerun-if-changed=src/ffi/wrapper.hpp");
    
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let manifest_dir = env::var("CARGO_MANIFEST_DIR").unwrap();
    
    // 1. Setup Adobe SDK (Find Windows or Mac SDK zip file or existing directory)
    // The SDK version rotates (26.0, 27.0, ...): locate the
    // "Premiere Pro <version> C++ SDK" root wherever it sits instead of
    // hardcoding one version.
    let find_sdk_headers = |base: &Path| -> Option<PathBuf> {
        for entry in fs::read_dir(base).ok()? {
            let p = entry.ok()?.path();
            if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                if name.starts_with("Premiere Pro") && name.ends_with("C++ SDK") {
                    return Some(p.join("Examples").join("Headers"));
                }
            }
        }
        None
    };

    let sdk_headers = if let Ok(custom_dir) = env::var("ADOBE_SDK_DIR") {
        PathBuf::from(custom_dir)
    } else {
        let manifest_sdk = PathBuf::from(&manifest_dir).join("sdk");
        let adobe_sdk_dir = out_dir.join("Adobe_Premiere_Pro_SDK");
        find_sdk_headers(&manifest_sdk)
            .or_else(|| find_sdk_headers(&adobe_sdk_dir))
            .unwrap_or_else(|| {
                let mut zip_path = manifest_sdk.join("Premiere Pro 26.0 C++ SDK Windows.zip");
                if !zip_path.exists() {
                    zip_path = manifest_sdk.join("Premiere Pro 26.0 C++ SDK Mac.zip");
                }

                fs::create_dir_all(&adobe_sdk_dir).unwrap();

                let file = std::fs::File::open(&zip_path).expect("Failed to open Adobe SDK zip (Neither Windows nor Mac zip found)");
                let mut archive = zip::ZipArchive::new(file).expect("Failed to parse zip archive");
                archive.extract(&adobe_sdk_dir).expect("Failed to extract Adobe SDK");

                find_sdk_headers(&adobe_sdk_dir)
                    .expect("Adobe SDK: no 'Premiere Pro * C++ SDK' directory found after extraction")
            })
    };

    // 2. Generate Premiere Pro Bindings
    let mut builder = bindgen::Builder::default()
        .header("src/ffi/wrapper.hpp")
        .rust_target(bindgen::RustTarget::nightly())
        .clang_arg(format!("-I{}", sdk_headers.display()))
        .clang_arg("-x")
        .clang_arg("c++")
        .clang_arg("-std=c++14")
        .layout_tests(false)
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()));

    // Add clang builtin includes if available
    if let Ok(llvm_path) = env::var("LIBCLANG_PATH") {
        let llvm_lib = PathBuf::from(llvm_path).parent().unwrap().join("lib").join("clang");
        if let Ok(entries) = fs::read_dir(llvm_lib) {
            for entry in entries.flatten() {
                let inc = entry.path().join("include");
                if inc.exists() {
                    builder = builder.clang_arg(format!("-isystem{}", inc.display()));
                }
            }
        }
    }
    // Also include system headers if present
    if target_os == "windows" {
        for sys_inc in &[
            r"C:\msys64\ucrt64\include",
            r"C:\msys64\mingw64\include",
        ] {
            let p = Path::new(sys_inc);
            if p.exists() {
                builder = builder.clang_arg(format!("-isystem{}", p.display()));
            }
        }
    } else if target_os == "macos" {
        // macOS SDK headers
        for sys_inc in &[
            "/Library/Developer/CommandLineTools/SDKs/MacOSX.sdk/usr/include",
            "/Applications/Xcode.app/Contents/Developer/Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk/usr/include",
            "/usr/local/include",
            "/usr/include",
        ] {
            let p = Path::new(sys_inc);
            if p.exists() {
                builder = builder.clang_arg(format!("-isystem{}", p.display()));
            }
        }
    } else {
        // Linux
        for sys_inc in &[
            "/usr/include",
            "/usr/local/include",
        ] {
            let p = Path::new(sys_inc);
            if p.exists() {
                builder = builder.clang_arg(format!("-isystem{}", p.display()));
            }
        }
    }

    let bindings = builder.generate();

    match bindings {
        Ok(b) => {
            let path = out_dir.join("pr_sdk_bindings.rs");
            b.write_to_file(&path)
                .expect("Couldn't write bindings!");
        }
        Err(e) => {
            panic!("Cannot generate bindings for Premiere Pro SDK: {:?}", e);
        }
    }

    // 3. Setup VCPKG and Compile FFmpeg statically
    let vcpkg_dir = if let Ok(root) = env::var("VCPKG_ROOT") {
        PathBuf::from(root)
    } else {
        out_dir.join("vcpkg")
    };
    
    let triplet = if target_os == "windows" {
        // Keep FFmpeg static and use the same MSVC runtime as Rust.
        "x64-windows-static-md"
    } else if target_os == "macos" {
        if target_arch == "aarch64" {
            "arm64-osx"
        } else {
            "x64-osx"
        }
    } else if target_os == "linux" {
        if target_arch == "aarch64" {
            "arm64-linux"
        } else {
            "x64-linux"
        }
    } else {
        "x64-osx"
    };

    let ffmpeg_features = if target_os == "windows" {
        "ffmpeg[core,avcodec,avformat,swscale,swresample,vpx,dav1d,aom,nvcodec,amf,qsv]"
    } else if target_os == "macos" {
        // NOTE: vcpkg ffmpeg port has no `zstd`/`videotoolbox` features;
        // VideoToolbox is enabled by the port itself on macOS.
        "ffmpeg[core,avcodec,avformat,swscale,swresample,vpx,dav1d,aom]"
    } else if target_os == "linux" {
        "ffmpeg[core,avcodec,avformat,swscale,swresample,vpx,dav1d,aom,vaapi,vdpau]"
    } else {
        "ffmpeg[core,avcodec,avformat,swscale,swresample,vpx,dav1d,aom]"
    };

    let skip_ffmpeg_build = env::var("SKIP_FFMPEG_BUILD").is_ok();

    if skip_ffmpeg_build {
        eprintln!("SKIP_FFMPEG_BUILD is set. Skipping vcpkg compilation.");
    } else if !vcpkg_dir.exists() {
        eprintln!("Cloning vcpkg and compiling FFmpeg from source. This will take 15-40 minutes!");
        
        let status = Command::new("git")
            .args(["clone", "https://github.com/microsoft/vcpkg.git", vcpkg_dir.to_str().unwrap()])
            .status().unwrap();
        if !status.success() { panic!("Failed to clone vcpkg"); }

        let status = Command::new("git")
            .args(["checkout", VCPKG_COMMIT])
            .current_dir(&vcpkg_dir)
            .status().unwrap();
        if !status.success() { panic!("Failed to check out pinned vcpkg revision {VCPKG_COMMIT}"); }

        let bootstrap_status = bootstrap_vcpkg(&vcpkg_dir, &target_os);
        if !bootstrap_status.success() { panic!("Failed to bootstrap vcpkg"); }

        hack_portfile(&vcpkg_dir);

        let vcpkg_binary = if target_os == "windows" {
            vcpkg_dir.join("vcpkg.exe")
        } else {
            vcpkg_dir.join("vcpkg")
        };

        let status = run_command_streaming(
            &vcpkg_binary,
            &[
                "install",
                &format!("{}:{}", ffmpeg_features, triplet),
            ],
            &vcpkg_dir
        );
            
        if !status.success() {
            panic!("Failed to install ffmpeg via vcpkg");
        }
    } else if env::var("SKIP_FFMPEG_UPDATE").is_err() {
        // --- AUTOMATIC FFMPEG UPDATE ---
        eprintln!("Checking for FFmpeg updates in vcpkg...");
        
        let _ = Command::new("git")
            .args(["checkout", "--", "ports/ffmpeg/portfile.cmake"])
            .current_dir(&vcpkg_dir)
            .status();

        // Keep the checkout on the pinned revision (see VCPKG_COMMIT) instead of
        // pulling the latest ports, which would bring in an ABI-incompatible FFmpeg.
        let head = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&vcpkg_dir)
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        let on_pinned_revision = head == VCPKG_COMMIT || {
            let _ = Command::new("git").args(["fetch", "origin"]).current_dir(&vcpkg_dir).status();
            Command::new("git")
                .args(["checkout", VCPKG_COMMIT])
                .current_dir(&vcpkg_dir)
                .status()
                .is_ok_and(|s| s.success())
                && bootstrap_vcpkg(&vcpkg_dir, &target_os).success()
        };

        if on_pinned_revision {
            hack_portfile(&vcpkg_dir);

            let vcpkg_binary = if target_os == "windows" {
                vcpkg_dir.join("vcpkg.exe")
            } else {
                vcpkg_dir.join("vcpkg")
            };

            let status = run_command_streaming(
                &vcpkg_binary,
                &[
                    "install",
                    &format!("{}:{}", ffmpeg_features, triplet),
                ],
                &vcpkg_dir
            );
            if !status.success() {
                println!("cargo:warning=Could not update FFmpeg; checking the existing installation.");
            }
        } else {
            println!("cargo:warning=Could not update vcpkg; using the existing FFmpeg installation.");
        }
    }

    if !skip_ffmpeg_build {
        unsafe {
            if env::var("VCPKG_ROOT").is_err() {
                env::set_var("VCPKG_ROOT", &vcpkg_dir);
            }
        }
        vcpkg::Config::new()
            .target_triplet(triplet)
            .find_package("ffmpeg")
            .expect("Failed to link ffmpeg from vcpkg");
    }

    // Link target-specific libraries
    if target_os == "windows" {
        println!("cargo:rustc-link-lib=Secur32");
        println!("cargo:rustc-link-lib=Ncrypt");
        println!("cargo:rustc-link-lib=Crypt32");
        println!("cargo:rustc-link-lib=Bcrypt");
        println!("cargo:rustc-link-lib=Ole32");
        println!("cargo:rustc-link-lib=User32");
        println!("cargo:rustc-link-lib=Advapi32");
    } else if target_os == "macos" {
        println!("cargo:rustc-link-lib=framework=CoreFoundation");
        println!("cargo:rustc-link-lib=framework=CoreVideo");
        println!("cargo:rustc-link-lib=framework=CoreMedia");
        println!("cargo:rustc-link-lib=framework=VideoToolbox");
        println!("cargo:rustc-link-lib=framework=Metal");
        println!("cargo:rustc-link-lib=framework=AudioToolbox");
        println!("cargo:rustc-link-lib=framework=Security");
        println!("cargo:rustc-link-lib=framework=AppKit");
        println!("cargo:rustc-link-lib=iconv");
        println!("cargo:rustc-link-lib=bz2");
        println!("cargo:rustc-link-lib=z");
        // NOTE: do NOT link lzma/zstd on macOS — they are not system libs and
        // vcpkg's ffmpeg build for arm64-osx does not require them.
    }


}
