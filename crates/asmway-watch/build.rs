//! Compiles the agent of the JVM, which the program carries in itself.

use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let source = "../asmway-jvm-agent/src/lib.rs";
    println!("cargo:rerun-if-changed={source}");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap_or_default()).join("jvm-agent.bin");
    // One of an earlier build would look like one of this.
    let _ = std::fs::remove_file(&out);
    let mut rustc = Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()));
    rustc
        .args(["--edition=2024", "--crate-type=cdylib", "--crate-name=asmway_jvm_agent", "-Copt-level=2"])
        .args(["-Cpanic=abort", "-Cstrip=symbols", source, "-o"])
        .arg(&out);
    if let Some(target) = env::var_os("TARGET") {
        rustc.arg("--target").arg(target);
    }
    if let Some(linker) = env::var_os("RUSTC_LINKER") {
        let mut option = std::ffi::OsString::from("-Clinker=");
        option.push(linker);
        rustc.arg(option);
    }
    // A target that cannot make a library, such as static musl, gets no agent.
    // It may also say that it succeeded and leave nothing.
    let built = rustc.status().is_ok_and(|status| status.success()) && out.is_file();
    if !built && std::fs::write(&out, []).is_err() {
        println!("cargo:warning=cannot write the agent of the JVM");
    }
}
