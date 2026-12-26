//! Embeds a Windows version resource in `ai-memory.exe`.
//!
//! SignPath Foundation signs only binaries that carry a product name and
//! product version (https://signpath.org/terms), and Explorer's Details tab
//! reads the same resource. Other targets get nothing.

use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let version = env::var("CARGO_PKG_VERSION").expect("cargo sets CARGO_PKG_VERSION");
    let numeric = numeric_version(&version);
    let rc = format!(
        r#"#include <winver.h>
1 VERSIONINFO
FILEVERSION {numeric}
PRODUCTVERSION {numeric}
FILEOS VOS_NT_WINDOWS32
FILETYPE VFT_APP
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "ProductName", "ai-memory"
      VALUE "FileDescription", "ai-memory: long-term memory for AI coding agents"
      VALUE "ProductVersion", "{version}"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "ai-memory"
      VALUE "OriginalFilename", "ai-memory.exe"
      VALUE "LegalCopyright", "MIT License"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    );

    let out = PathBuf::from(env::var("OUT_DIR").expect("cargo sets OUT_DIR")).join("ai-memory.rc");
    fs::write(&out, rc).expect("write the version resource script");
    // A host without a resource compiler (a cross build with no `llvm-rc`, a
    // GNU toolchain with no `windres`) still builds, with a warning; the release
    // workflow refuses an exe whose embedded version does not match the tag.
    match embed_resource::compile_for(&out, ["ai-memory"], embed_resource::NONE) {
        embed_resource::CompilationResult::NotAttempted(why) => {
            println!("cargo:warning=ai-memory.exe built without a version resource: {why}");
        }
        result => {
            if let Err(err) = result.manifest_optional() {
                panic!("compiling the Windows version resource failed: {err:?}");
            }
        }
    }
}

/// `3.8.1` or `3.9.0-rc.1` → `3,8,1,0`: the four 16-bit fields a version
/// resource stores. A pre-release suffix keeps only its numeric core.
fn numeric_version(version: &str) -> String {
    let core = version.split(['-', '+']).next().unwrap_or(version);
    let mut parts: Vec<u16> = core
        .split('.')
        .map(|part| part.parse().unwrap_or(0))
        .collect();
    parts.resize(4, 0);
    parts
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(",")
}
