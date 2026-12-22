use std::{fs, path::Path, process::Command};
use vergen_gitcl::{Emitter, Gitcl};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let aries_manifest_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../engine/aries-engine/Cargo.toml");
    println!("cargo:rerun-if-changed={}", aries_manifest_path.display());
    let aries_manifest: toml::Table = fs::read_to_string(aries_manifest_path)?.parse()?;
    let aries_version = aries_manifest
        .get("package")
        .and_then(|package| package.get("version"))
        .and_then(toml::Value::as_str)
        .ok_or("Aries's package.version must be a string")?;
    println!("cargo:rustc-env=ARIES_VERSION={aries_version}");

    // Git details are optional: builds from a source copy without a git
    // checkout get vergen's placeholder values instead of failing.
    let in_git = Command::new("git")
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .is_ok_and(|output| output.status.success());
    if !in_git {
        println!("cargo:rustc-env=VERGEN_GIT_SHA=aries-{aries_version}");
        return Ok(());
    }
    let git = Gitcl::builder().sha(false).build();
    Emitter::default().add_instructions(&git)?.emit()?;

    // vergen-gitcl 10.0.2 resolves `--git-dir` to the per-worktree directory,
    // then looks for the branch ref below it. Linked worktrees keep branch refs
    // in the common Git directory instead, so make that dependency explicit.
    let Ok(symbolic_ref) = Command::new("git")
        .args(["symbolic-ref", "--quiet", "HEAD"])
        .output()
    else {
        return Ok(());
    };
    if symbolic_ref.status.success() {
        let symbolic_ref = String::from_utf8(symbolic_ref.stdout)?;
        let ref_path = Command::new("git")
            .args(["rev-parse", "--git-path", symbolic_ref.trim()])
            .output()?;
        if !ref_path.status.success() {
            return Ok(());
        }
        println!(
            "cargo:rerun-if-changed={}",
            String::from_utf8(ref_path.stdout)?.trim()
        );
    }
    Ok(())
}
