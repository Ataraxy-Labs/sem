#![cfg(unix)]

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use tempfile::TempDir;

const WAITING: &str = r#"{"event":"impact_miss_lock_waiting"}"#;
const HOLDER_ENV: &str = "SEM_TEST_IMPACT_LOCK_HOLDER";

struct Fixture {
    repo: TempDir,
    cache: TempDir,
    lock_path: PathBuf,
}

impl Fixture {
    fn new() -> Self {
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
            "export function target() { return 1; }\n",
        )
        .unwrap();
        let canonical = repo.path().canonicalize().unwrap();
        let cachedir = sem_core::persist::disk_cache::cache_dir_for_repo(&canonical)
            .map(|p| cache.path().join(p.file_name().unwrap()))
            .unwrap();
        fs::create_dir_all(&cachedir).unwrap();
        Self {
            repo,
            cache,
            lock_path: cachedir.join("impact-miss.lock"),
        }
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_sem"));
        cmd.current_dir(self.repo.path())
            .env("SEM_CACHE_DIR", self.cache.path())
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

    fn lock(&self) -> File {
        lock_path(&self.lock_path)
    }

    fn query(&self) -> Observed {
        Observed::spawn(self.command(), WAITING)
    }

    fn uncached(&self) -> Output {
        self.command().arg("--no-cache").output().unwrap()
    }
}

fn lock_path(path: &Path) -> File {
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .unwrap();
    lock.lock().unwrap();
    lock
}

struct Observed {
    child: Child,
    ready: Receiver<()>,
    stderr: Option<JoinHandle<Vec<u8>>>,
}

impl Observed {
    fn spawn(mut command: Command, marker: &'static str) -> Self {
        command.stdout(Stdio::piped());
        Self::spawn_with_configured_stdout(command, marker)
    }

    fn spawn_with_configured_stdout(mut command: Command, marker: &'static str) -> Self {
        let mut child = command.stderr(Stdio::piped()).spawn().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (tx, ready) = mpsc::channel();
        let stderr = thread::spawn(move || {
            let mut stream = BufReader::new(stderr);
            let mut output = Vec::new();
            let mut line = Vec::new();
            while stream.read_until(b'\n', &mut line).unwrap() != 0 {
                if line.strip_suffix(b"\n") == Some(marker.as_bytes()) {
                    let _ = tx.send(());
                }
                output.append(&mut line);
            }
            output
        });
        Self {
            child,
            ready,
            stderr: Some(stderr),
        }
    }

    fn reached_marker(&self) {
        self.ready.recv_timeout(Duration::from_secs(4)).unwrap();
    }

    fn kill(&mut self) {
        self.child.kill().unwrap();
        assert!(!self.child.wait().unwrap().success());
    }

    fn output(mut self) -> Output {
        let mut stdout = Vec::new();
        self.child
            .stdout
            .take()
            .unwrap()
            .read_to_end(&mut stdout)
            .unwrap();
        self.output_with_stdout(stdout)
    }

    fn output_with_stdout(mut self, stdout: Vec<u8>) -> Output {
        let status = self.child.wait().unwrap();
        let stderr = self.stderr.take().unwrap().join().unwrap();
        Output {
            status,
            stdout,
            stderr,
        }
    }
}

impl Drop for Observed {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn phase(output: &Output, name: &str) -> Option<f64> {
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{err}");
    err.lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|record| record["phases"].as_array().cloned())
        .flatten()
        .find(|item| item["name"] == name)
        .and_then(|item| item["durationMs"].as_f64())
}

#[test]
fn confirmed_waiters_reuse_the_cold_build_and_warm_queries_bypass_lock() {
    let f = Fixture::new();
    let holder = f.lock();
    let queries: Vec<_> = (0..4).map(|_| f.query()).collect();
    // Every query has actually tried the lock and received WouldBlock. Without
    // this barrier, some processes could instead enter on a warm index.
    for q in &queries {
        q.reached_marker();
    }
    drop(holder);
    let results: Vec<_> = queries.into_iter().map(Observed::output).collect();
    assert_eq!(
        results
            .iter()
            .filter(|r| phase(r, "full_graph_build").is_some())
            .count(),
        1
    );
    assert_eq!(
        results
            .iter()
            .filter(|r| phase(r, "index_impact_all").is_some())
            .count(),
        3
    );
    for r in &results {
        assert!(phase(r, "impact_miss_lock_waiting").is_some());
        assert!(phase(r, "impact_miss_lock").is_some());
        assert_eq!(r.stdout, results[0].stdout);
    }

    let holder = f.lock();
    let warm = f.command().output().unwrap();
    assert!(phase(&warm, "index_impact_all").is_some());
    assert!(phase(&warm, "impact_miss_lock").is_none());
    assert!(phase(&warm, "impact_miss_lock_waiting").is_none());
    assert_eq!(warm.stdout, results[0].stdout);
    drop(holder);
    let uncached = f.uncached();
    assert!(phase(&uncached, "full_graph_build").is_some());
    assert!(phase(&uncached, "impact_miss_lock_waiting").is_none());
    assert_eq!(uncached.stdout, results[0].stdout);
}

#[test]
fn held_lock_times_out_and_answers_via_original_path() {
    let f = Fixture::new();
    let holder = f.lock();
    let q = f.query();
    q.reached_marker();
    let result = q.output();
    // Still held: a success cannot have come from acquiring this lock.
    drop(holder);
    let waited = phase(&result, "impact_miss_lock_timeout").unwrap();
    assert!(waited >= 4900.0, "reported wait {waited} ms");
    assert!(phase(&result, "impact_miss_lock").is_none());
    assert!(phase(&result, "full_graph_build").is_some());
    assert_eq!(result.stdout, f.uncached().stdout);
}

#[test]
fn waiter_acquires_lock_when_holder_process_dies() {
    // Run this same test in a child so the kernel, not drop() in the
    // test process, performs the abrupt-release path.
    if let Some(path) = std::env::var_os(HOLDER_ENV) {
        let _holder = lock_path(Path::new(&path));
        eprintln!("holder locked");
        loop {
            thread::park();
        }
    }
    let f = Fixture::new();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.env(HOLDER_ENV, &f.lock_path).args([
        "--exact",
        "waiter_acquires_lock_when_holder_process_dies",
        "--nocapture",
    ]);
    let mut holder = Observed::spawn(command, "holder locked");
    holder.reached_marker();
    let q = f.query();
    q.reached_marker();
    holder.kill();
    let result = q.output();
    assert!(phase(&result, "impact_miss_lock").is_some());
    assert!(phase(&result, "impact_miss_lock_timeout").is_none());
    assert!(phase(&result, "full_graph_build").is_some());
    assert_eq!(result.stdout, f.uncached().stdout);
}

#[test]
fn changed_worktree_revalidates_before_waiters_return() {
    let f = Fixture::new();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(f.repo.path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    };
    git(&["add", "src/lib.ts"]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "commit",
        "-qm",
        "fixture",
    ]);
    let head = git(&["rev-parse", "HEAD"]);
    let before = f.command().output().unwrap();
    assert!(phase(&before, "full_graph_build").is_some());
    fs::write(
        f.repo.path().join("src/caller.ts"),
        "import { target } from './lib';\nexport function caller() { return target(); }\n",
    )
    .unwrap();
    assert_eq!(head, git(&["rev-parse", "HEAD"]));
    let holder = f.lock();
    let queries = [f.query(), f.query()];
    for q in &queries {
        q.reached_marker();
    }
    drop(holder);
    let results = queries.map(Observed::output);
    assert_eq!(
        results
            .iter()
            .filter(|r| phase(r, "full_graph_build").is_some()
                || phase(r, "incremental_graph_rebuild").is_some())
            .count(),
        1
    );
    assert_eq!(
        results
            .iter()
            .filter(|r| phase(r, "index_impact_all").is_some()
                || phase(r, "cache_topology_load").is_some()
                || phase(r, "cache_full_load").is_some())
            .count(),
        1
    );
    let reference = f.uncached();
    assert!(phase(&reference, "full_graph_build").is_some());
    let json = |bytes: &[u8]| serde_json::from_slice::<serde_json::Value>(bytes).unwrap();
    let expected = json(&reference.stdout);
    assert_ne!(json(&before.stdout)["dependents"], expected["dependents"]);
    for result in results {
        assert!(phase(&result, "impact_miss_lock_waiting").is_some());
        assert_eq!(json(&result.stdout), expected);
    }
}

#[test]
fn graph_publication_releases_lock_while_builder_stdout_is_blocked() {
    use std::io::{ErrorKind, Write};
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;

    let f = Fixture::new();
    let holder = f.lock();
    // Fill the socket before giving it to the child. Not reading the other
    // end means the builder cannot return merely by serializing a small JSON.
    let (mut writer, reader) = UnixStream::pair().unwrap();
    writer.set_nonblocking(true).unwrap();
    let mut filled = 0;
    loop {
        match writer.write(&[b'x'; 4096]) {
            Ok(n) => filled += n,
            Err(err) if err.kind() == ErrorKind::WouldBlock => break,
            Err(err) => panic!("prefill: {err}"),
        }
    }
    assert!(filled > 0);
    writer.set_nonblocking(false).unwrap();
    let mut command = f.command();
    command.stdout(Stdio::from(OwnedFd::from(writer)));
    let mut builder =
        Observed::spawn_with_configured_stdout(command, r#"{"event":"impact_miss_lock_released"}"#);
    drop(holder);
    builder.reached_marker();
    assert!(builder.child.try_wait().unwrap().is_none());

    let reader_result = f.command().output().unwrap();
    assert!(phase(&reader_result, "index_impact_all").is_some());
    assert!(phase(&reader_result, "full_graph_build").is_none());
    // Do not accept a coincidental warm index hit as proof the lock was
    // released: acquire the same underlying lock while stdout is blocked.
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&f.lock_path)
        .unwrap();
    lock.try_lock().unwrap();
    assert!(builder.child.try_wait().unwrap().is_none());
    drop(lock);

    let mut all = Vec::new();
    BufReader::new(reader).read_to_end(&mut all).unwrap();
    let output = builder.output_with_stdout(all.split_off(filled));
    assert!(phase(&output, "full_graph_build").is_some());
    assert_eq!(output.stdout, reader_result.stdout);
}
