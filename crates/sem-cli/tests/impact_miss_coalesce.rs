#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use tempfile::TempDir;

fn impact(repo: &Path, cache: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sem"));
    cmd.current_dir(repo)
        .env("SEM_CACHE_DIR", cache)
        .env("SEM_TIMINGS", "json")
        .env("SEM_IMPACT_COALESCE", "1")
        .env("SEM_NO_TELEMETRY", "1")
        .env("SEM_CLOUD", "0")
        .env_remove("SEM_NO_INDEX")
        .args([
            "impact",
            "--entity-id",
            "src/lib.ts::function::target",
            "--json",
        ]);
    cmd
}

fn phase(output: &Output, name: &str) -> bool {
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{err}");
    err.lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|record| record["phases"].as_array().cloned())
        .flatten()
        .any(|item| item["name"] == name)
}

#[test]
fn cold_queries_share_a_build_and_warm_queries_do_not_wait() {
    let repo = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(repo.path())
            .status()
            .unwrap()
            .success()
    );
    fs::create_dir(repo.path().join("src")).unwrap();
    fs::write(
        repo.path().join("src/lib.ts"),
        "export function target() { return 1; }\nexport function caller() { return target(); }\n",
    )
    .unwrap();
    let canonical = repo.path().canonicalize().unwrap();
    let cachedir = sem_core::persist::disk_cache::cache_dir_for_repo(&canonical)
        .map(|p| cache.path().join(p.file_name().unwrap()))
        .unwrap();
    fs::create_dir_all(&cachedir).unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(cachedir.join("impact-miss.lock"))
        .unwrap();
    lock.lock().unwrap();
    let children: Vec<_> = (0..4)
        .map(|_| {
            impact(repo.path(), cache.path())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    drop(lock);
    let cold: Vec<_> = children
        .into_iter()
        .map(|child| child.wait_with_output().unwrap())
        .collect();
    assert_eq!(
        cold.iter().filter(|r| phase(r, "full_graph_build")).count(),
        1
    );
    assert!(cold.iter().all(|r| r.stdout == cold[0].stdout));

    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(cachedir.join("impact-miss.lock"))
        .unwrap();
    lock.lock().unwrap();
    let warm = impact(repo.path(), cache.path()).output().unwrap();
    assert!(phase(&warm, "index_impact_all"));
    assert!(!phase(&warm, "impact_miss_lock"));
    assert_eq!(warm.stdout, cold[0].stdout);
    drop(lock);

    let uncached = impact(repo.path(), cache.path())
        .arg("--no-cache")
        .output()
        .unwrap();
    assert!(phase(&uncached, "full_graph_build"));
    assert!(!phase(&uncached, "impact_miss_lock"));
    assert_eq!(uncached.stdout, cold[0].stdout);
}
