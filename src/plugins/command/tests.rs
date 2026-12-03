use super::run_command;
use std::{
    fs,
    net::{SocketAddr, TcpListener},
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};
use tokio::time::{sleep, timeout};

const FIXTURE_NAME: &str = "saytype-process-fixture";

fn fixture_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().unwrap();
    (exe.file_stem()?.to_str()? == FIXTURE_NAME).then(|| exe.parent().unwrap().to_owned())
}

fn helper_args(name: &str) -> Vec<String> {
    // libtest lists paths relative to the crate root.
    let (_, module) = module_path!().split_once("::").unwrap();
    vec![
        "--exact".into(),
        format!("{module}::{name}"),
        "--ignored".into(),
        "--nocapture".into(),
    ]
}

// A second copy of this test executable acts as the plugin entry point, so
// these tests work without a shell, Python or a real recognizer on either OS.
fn fixture(wait_for_cancel: bool) -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .join(format!("{FIXTURE_NAME}{}", std::env::consts::EXE_SUFFIX));
    let source = std::env::current_exe().unwrap();
    if fs::hard_link(&source, &path).is_err() {
        fs::copy(&source, &path).unwrap();
    }
    if wait_for_cancel {
        fs::write(dir.path().join("wait"), b"").unwrap();
    }
    (dir, path.to_str().unwrap().to_owned())
}

#[test]
#[ignore = "subprocess fixture; invoked by the process-tree tests"]
fn fixture_descendant() {
    let Some(dir) = fixture_dir() else { return };
    // Holding a loopback port lets the test observe an actual process exit
    // on Windows as well as Unix, without probing or killing unrelated PIDs.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    fs::write(
        dir.join("port.tmp"),
        listener.local_addr().unwrap().to_string(),
    )
    .unwrap();
    fs::rename(dir.join("port.tmp"), dir.join("port")).unwrap();
    std::thread::sleep(Duration::from_secs(15));
    drop(listener);
}

#[test]
#[ignore = "subprocess fixture; invoked by the process-tree tests"]
#[allow(clippy::zombie_processes)] // This fixture intentionally lets its parent plugin own the process tree.
fn fixture_parent() {
    let Some(dir) = fixture_dir() else { return };
    // Inherit all three pipes intentionally, including the parent's stdout.
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(helper_args("fixture_descendant"))
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !dir.join("port").exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(dir.join("port").exists());
    if dir.join("wait").exists() {
        child.wait().unwrap();
    }
    // Normal completion deliberately leaves the helper alive with the pipe.
}

async fn ready(dir: &Path) -> SocketAddr {
    loop {
        if let Ok(text) = fs::read_to_string(dir.join("port")) {
            return text.parse().unwrap();
        }
        sleep(Duration::from_millis(10)).await;
    }
}

async fn assert_released(addr: SocketAddr) {
    timeout(Duration::from_secs(4), async {
        while TcpListener::bind(addr).is_err() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the descendant outlived the plugin call");
}

#[tokio::test]
async fn leader_exit_releases_descendant_and_inherited_pipes() {
    let (dir, exe) = fixture(false);
    let args = helper_args("fixture_parent");
    timeout(Duration::from_secs(10), run_command(&exe, &args, vec![]))
        .await
        .expect("plugin pipes remained open after the entry point exited")
        .unwrap();
    let addr = fs::read_to_string(dir.path().join("port"))
        .expect("descendant never started")
        .parse()
        .unwrap();
    assert_released(addr).await;
}

#[tokio::test]
async fn deadline_cancels_the_whole_process_tree() {
    let (dir, exe) = fixture(true);
    let args = helper_args("fixture_parent");
    let mut pending = Box::pin(run_command(&exe, &args, vec![]));
    let addr = tokio::select! {
        ready = timeout(Duration::from_secs(10), ready(dir.path())) => ready.unwrap(),
        result = &mut pending => panic!("fixture stopped before cancellation: {result:?}"),
    };
    assert!(TcpListener::bind(addr).is_err());
    assert!(timeout(Duration::from_millis(15), pending).await.is_err());
    assert_released(addr).await;
}

#[tokio::test]
async fn task_abort_releases_grandchild() {
    let (dir, exe) = fixture(true);
    let task =
        tokio::spawn(
            async move { run_command(&exe, &helper_args("fixture_parent"), vec![]).await },
        );
    let addr = timeout(Duration::from_secs(10), ready(dir.path()))
        .await
        .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_released(addr).await;
}
