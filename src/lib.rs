use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::process::Command;

/// Call from your tool's `build.rs` to embed the git commit hash and a
/// source file hash into the binary.
///
/// Sets two env vars:
/// - `LATEST_GIT_HASH` — the current git HEAD commit
/// - `LATEST_SOURCE_HASH` — a hash of all source files (catches uncommitted changes)
///
/// ```no_run
/// // build.rs
/// fn main() {
///     latest::write_build_hash();
/// }
/// ```
///
/// Then in `main.rs`:
///
/// ```ignore
/// fn main() {
///     latest::ensure_latest(
///         env!("LATEST_GIT_HASH"),
///         env!("LATEST_SOURCE_HASH"),
///         env!("CARGO_MANIFEST_DIR"),
///     );
///     // ... rest of tool
/// }
/// ```
pub fn write_build_hash() {
    // Git commit hash
    let git_hash = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "unknown".into());

    println!("cargo:rustc-env=LATEST_GIT_HASH={git_hash}");

    // Source file hash
    let src_hash = source_hash(".");
    println!("cargo:rustc-env=LATEST_SOURCE_HASH={src_hash}");

    println!("cargo:rerun-if-changed=src/");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-changed=.git/refs/");
}

/// Two-stage freshness check:
/// 1. Compare git commit — fast, catches committed changes
/// 2. If git matches, compare source hash — catches uncommitted edits
///
/// If either detects a change, rebuilds via `cargo install --path` and exits.
///
/// Failures are printed to stderr but never prevent the tool from starting.
pub fn ensure_latest(compiled_git_hash: &str, compiled_source_hash: &str, repo_path: &str) {
    if let Err(e) = try_update(compiled_git_hash, compiled_source_hash, repo_path) {
        eprintln!("[latest] update check skipped: {e}");
    }
}

fn try_update(
    compiled_git_hash: &str,
    compiled_source_hash: &str,
    repo_path: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let repo = Path::new(repo_path);
    if !repo.join("Cargo.toml").exists() {
        return Err(format!("not a valid crate root: {repo_path}").into());
    }

    // Stage 1: git commit check
    if compiled_git_hash != "unknown" {
        let output = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(repo)
            .output()
            .map_err(|e| format!("git: {e}"))?;

        if output.status.success() {
            let head = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if head != compiled_git_hash {
                eprintln!(
                    "[latest] new commits ({} -> {}), rebuilding...",
                    &compiled_git_hash[..8.min(compiled_git_hash.len())],
                    &head[..8.min(head.len())],
                );
                return rebuild(repo_path);
            }
        }
    }

    // Stage 2: source file hash (catches uncommitted changes)
    if compiled_source_hash != "unknown" {
        let current = source_hash(repo_path);
        if current != compiled_source_hash {
            eprintln!(
                "[latest] source files changed ({} -> {}), rebuilding...",
                &compiled_source_hash[..8.min(compiled_source_hash.len())],
                &current[..8.min(current.len())],
            );
            return rebuild(repo_path);
        }
    }

    Ok(())
}

fn rebuild(repo_path: &str) -> Result<(), Box<dyn std::error::Error>> {
    let status = Command::new("cargo")
        .args(["install", "--path", repo_path, "--force", "--quiet"])
        .status()?;

    if status.success() {
        eprintln!("[latest] rebuilt — please re-run the command.");
        std::process::exit(0);
    } else {
        eprintln!("[latest] rebuild failed (exit {})", status);
    }

    Ok(())
}

/// Compute a stable hash over all source-relevant files in `root`.
fn source_hash(root: &str) -> String {
    let root = Path::new(root);
    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();

    // Collect .rs files under src/
    if let Ok(entries) = collect_rs_files(&root.join("src")) {
        for (rel, content) in entries {
            files.insert(format!("src/{rel}"), content);
        }
    }

    // Include build.rs and Cargo.toml if they exist
    for name in ["build.rs", "Cargo.toml"] {
        if let Ok(content) = fs::read(root.join(name)) {
            files.insert(name.to_string(), content);
        }
    }

    let mut hasher: u64 = 5381;
    for (path, content) in &files {
        for b in path.bytes() {
            hasher = hasher.wrapping_mul(33).wrapping_add(b as u64);
        }
        for b in content {
            hasher = hasher.wrapping_mul(33).wrapping_add(*b as u64);
        }
    }

    let mut hex = String::with_capacity(16);
    let _ = write!(hex, "{hasher:016x}");
    hex
}

/// Recursively collect all `.rs` files under `dir`, returning relative paths.
fn collect_rs_files(dir: &Path) -> Result<Vec<(String, Vec<u8>)>, std::io::Error> {
    let mut result = Vec::new();
    collect_rs_recursive(dir, dir, &mut result)?;
    Ok(result)
}

fn collect_rs_recursive(
    base: &Path,
    dir: &Path,
    result: &mut Vec<(String, Vec<u8>)>,
) -> Result<(), std::io::Error> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_rs_recursive(base, &path, result)?;
        } else if path.extension().is_some_and(|e| e == "rs") {
            let rel = path
                .strip_prefix(base)
                .unwrap_or(&path)
                .to_string_lossy()
                .to_string();
            let content = fs::read(&path)?;
            result.push((rel, content));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_hashes_are_noop() {
        assert!(try_update("unknown", "unknown", ".").is_ok());
    }

    #[test]
    fn bad_path_is_err() {
        assert!(try_update("abc", "def", "/nonexistent/path").is_err());
    }

    #[test]
    fn hash_is_deterministic() {
        let h1 = source_hash(".");
        let h2 = source_hash(".");
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), 16);
    }
}
