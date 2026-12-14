use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(has_compiled_spv)");

    let shaders = [
        "shaders/downsample13tap.comp",
        "shaders/liquid_glass.vert",
        "shaders/liquid_glass.frag",
        "shaders/wave_sweep.vert",
        "shaders/wave_sweep.frag",
        "shaders/wave_particles.vert",
        "shaders/wave_particles.frag",
    ];

    for shader in &shaders {
        println!("cargo:rerun-if-changed={shader}");
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let spv_dir = out_dir.join("spv");
    std::fs::create_dir_all(&spv_dir).expect("failed to create OUT_DIR/spv");

    let has_glslc = Command::new("glslc").arg("--version").output().is_ok();
    let has_glslang = !has_glslc
        && Command::new("glslangValidator")
            .arg("--version")
            .output()
            .is_ok();

    if !has_glslc && !has_glslang {
        println!("cargo:warning=Neither glslc nor glslangValidator found in PATH; skipping SPIR-V compilation during build. Run scripts/compile_shaders.sh manually.");
        return;
    }

    for shader in &shaders {
        let src = Path::new(shader);
        let file_name = src.file_name().unwrap().to_string_lossy();
        let dst = spv_dir.join(format!("{file_name}.spv"));

        let status = if has_glslc {
            Command::new("glslc")
                .arg("--target-env=vulkan1.3")
                .arg("-O")
                .arg(src)
                .arg("-o")
                .arg(&dst)
                .status()
                .expect("failed to execute glslc")
        } else {
            Command::new("glslangValidator")
                .arg("--target-env")
                .arg("vulkan1.3")
                .arg("-V")
                .arg(src)
                .arg("-o")
                .arg(&dst)
                .status()
                .expect("failed to execute glslangValidator")
        };

        if !status.success() {
            panic!("shader compiler failed compiling {shader}");
        }
    }

    println!("cargo::rustc-cfg=has_compiled_spv");
}
