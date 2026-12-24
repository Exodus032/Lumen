//! Lumen patch: rewritten for x86-64 only (no other assembly is vendored), and
//! without `nasm` the crate falls back to its Rust code instead of failing.

use std::env;
use std::fs;
use std::path::PathBuf;

const FILES: &[&str] = &[
    "cdef16_avx2",
    "cdef16_avx512",
    "cdef16_sse",
    "cdef_avx2",
    "cdef_avx512",
    "cdef_sse",
    "filmgrain16_avx2",
    "filmgrain16_avx512",
    "filmgrain16_sse",
    "filmgrain_avx2",
    "filmgrain_avx512",
    "filmgrain_sse",
    "ipred16_avx2",
    "ipred16_avx512",
    "ipred16_sse",
    "ipred_avx2",
    "ipred_avx512",
    "ipred_sse",
    "itx16_avx2",
    "itx16_avx512",
    "itx16_sse",
    "itx_avx2",
    "itx_avx512",
    "itx_sse",
    "loopfilter16_avx2",
    "loopfilter16_avx512",
    "loopfilter16_sse",
    "loopfilter_avx2",
    "loopfilter_avx512",
    "loopfilter_sse",
    "looprestoration16_avx2",
    "looprestoration16_avx512",
    "looprestoration16_sse",
    "looprestoration_avx2",
    "looprestoration_avx512",
    "looprestoration_sse",
    "mc16_avx2",
    "mc16_avx512",
    "mc16_sse",
    "mc_avx2",
    "mc_avx512",
    "mc_sse",
    "msac",
    "pal",
    "refmvs",
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/x86");
    println!("cargo:rerun-if-changed=src/ext");
    println!("cargo:rerun-if-env-changed=NASM");
    if env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("x86_64") {
        return;
    }
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let vex = env::var("CARGO_CFG_TARGET_FEATURE").is_ok_and(|f| f.split(',').any(|f| f == "avx"));
    let config = format!(
        "%define CONFIG_ASM 1\n\
         %define CONFIG_LOG 1\n\
         %define private_prefix dav1d\n\
         %define ARCH_X86_32 0\n\
         %define ARCH_X86_64 1\n\
         %define STACK_ALIGNMENT 16\n\
         %define PIC 1\n\
         %define FORCE_VEX_ENCODING {}\n",
        u8::from(vex)
    );
    fs::write(out.join("config.asm"), config).unwrap();

    let mut nasm = nasm_rs::Build::new();
    nasm.min_version(2, 14, 0);
    nasm.files(FILES.iter().map(|name| format!("src/x86/{name}.asm")));
    nasm.flag(&format!("-I{}/", out.display()));
    nasm.flag("-Isrc/");
    match nasm.compile_objects() {
        Ok(objects) => {
            cc::Build::new().objects(objects).compile("rav1dasm");
            println!("cargo:rustc-cfg=feature=\"asm\"");
        }
        Err(error) => println!(
            "cargo:warning=AV1 is decoded several times slower in this build: rav1d's assembly \
             needs nasm 2.14 or newer in PATH or in the variable NASM (https://nasm.us). {error}"
        ),
    }
}
