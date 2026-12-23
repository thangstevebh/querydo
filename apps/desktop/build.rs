//! The commit and the day of the build that About shows. `scripts/bundle-macos.sh` sets both; a
//! plain `cargo build` reads them from git and the clock.

use std::path::Path;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=QD_COMMIT");
    println!("cargo:rerun-if-env-changed=QD_BUILD_DATE");
    // A new commit moves the branch's ref, not HEAD itself.
    if let Some(git_dir) = output("git", &["rev-parse", "--git-dir"]) {
        let git_dir = Path::new(&git_dir);
        let mut watched = vec![git_dir.join("HEAD"), git_dir.join("packed-refs")];
        if let Some(head) = output("git", &["symbolic-ref", "-q", "HEAD"]) {
            watched.push(git_dir.join(head));
        }
        for path in watched.iter().filter(|path| path.exists()) {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
    let commit = given("QD_COMMIT")
        .or_else(|| output("git", &["rev-parse", "--short=7", "HEAD"]))
        .unwrap_or_else(|| "unknown".to_owned());
    let date = given("QD_BUILD_DATE")
        .or_else(|| output("date", &["+%Y-%m-%d"]))
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=QD_COMMIT={commit}");
    println!("cargo:rustc-env=QD_BUILD_DATE={date}");
}

fn given(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn output(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (!text.is_empty()).then_some(text)
}
