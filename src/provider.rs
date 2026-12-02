use anyhow::{anyhow, bail, ensure, Context, Result};
use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use reqwest::{
    header::{ACCEPT, CONTENT_TYPE},
    Client, Url,
};
use serde::Deserialize;
use std::{
    process::{ExitStatus, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
};

const TIMEOUT: Duration = Duration::from_secs(60);
const MAX_RESPONSE: usize = 1024 * 1024;
const MAX_DIAGNOSTICS: usize = 4096;

#[derive(Clone)]
pub enum Provider {
    Xfyun,
    Llm(crate::llm::Llm),
    Http {
        client: Client,
        url: Url,
        token: Option<String>,
    },
    Command {
        program: String,
        args: Vec<String>,
    },
}

#[derive(Deserialize)]
struct Transcript {
    text: String,
}

pub struct Output {
    pub text: String,
    pub diagnostics: String,
}

impl Provider {
    pub fn http(url: Url, token: Option<String>) -> Result<Self> {
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(TIMEOUT)
            .build()?;
        Ok(Self::Http { client, url, token })
    }

    pub async fn transcribe(&self, wav: Vec<u8>) -> Result<Output> {
        let (body, diagnostics) = match self {
            Self::Llm(model) => {
                return Ok(Output {
                    text: model.transcribe(&wav).await?,
                    diagnostics: String::new(),
                });
            }
            Self::Xfyun => {
                return Ok(Output {
                    text: crate::xfyun::transcribe(&wav).await?,
                    diagnostics: String::new(),
                })
            }
            Self::Http { client, url, token } => {
                let mut request = client
                    .post(url.clone())
                    .header(CONTENT_TYPE, "audio/wav")
                    .header(ACCEPT, "application/json")
                    .body(wav);
                if let Some(token) = token {
                    request = request.bearer_auth(token);
                }
                let mut response = request
                    .send()
                    .await
                    .map_err(|e| e.without_url())
                    .context("请求识别服务失败")?;
                let status = response.status();
                let mut body = Vec::new();
                while let Some(chunk) = response.chunk().await.map_err(|e| e.without_url())? {
                    ensure!(chunk.len() <= MAX_RESPONSE - body.len(), "插件响应过大");
                    body.extend_from_slice(&chunk);
                }
                if status != reqwest::StatusCode::OK {
                    let reason = serde_json::from_slice::<serde_json::Value>(&body)
                        .ok()
                        .and_then(|v| {
                            v.get("error")?
                                .as_str()
                                .map(|s| s.chars().take(512).collect::<String>())
                        })
                        .unwrap_or_default();
                    bail!("识别服务 HTTP {status} {reason}");
                }
                (body, String::new())
            }
            Self::Command { program, args } => {
                tokio::time::timeout(TIMEOUT, command(program, args, wav))
                    .await
                    .context("语音插件调用超时")??
            }
        };
        let result: Transcript = serde_json::from_slice(&body)
            .map_err(|e| anyhow!("插件响应应为含 text 字符串的 JSON: {e} {diagnostics}"))?;
        Ok(Output {
            text: result.text,
            diagnostics,
        })
    }
}

// The group/job is created before the child executes any plugin code.
struct PluginTree(Box<dyn ChildWrapper>);

impl PluginTree {
    async fn wait_for_leader(mut self) -> std::io::Result<ExitStatus> {
        // The command is complete when its entry point exits. A helper may still
        // have inherited stdout/stderr; dropping the group here closes those pipes.
        self.0.inner_mut().wait().await
    }
}

impl Drop for PluginTree {
    fn drop(&mut self) {
        // Runs on success, error, timeout and task cancellation. The inner Tokio
        // child also has kill_on_drop for leader reaping during cancellation.
        let _ = self.0.start_kill();
    }
}

pub(crate) async fn command(
    program: &str,
    args: &[String],
    input_data: Vec<u8>,
) -> Result<(Vec<u8>, String)> {
    let mut process = Command::new(program);
    process
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut wrapped = CommandWrap::from(process);
    wrapped.wrap(KillOnDrop);
    #[cfg(unix)]
    wrapped.wrap(process_wrap::tokio::ProcessGroup::leader());
    #[cfg(windows)]
    {
        use process_wrap::tokio::{CreationFlags, JobObject};
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;
        wrapped
            .wrap(CreationFlags(CREATE_NO_WINDOW.0))
            .wrap(JobObject);
    }
    let mut tree = PluginTree(
        wrapped
            .spawn()
            .with_context(|| format!("启动本地插件 {program}"))?,
    );
    let mut input = tree.0.stdin().take().context("插件标准输入不可用")?;
    let output = tree.0.stdout().take().context("插件标准输出不可用")?;
    let errors = tree.0.stderr().take().context("插件标准错误不可用")?;
    let write_input = async move {
        // A process reporting a configuration error may exit without consuming its input.
        let result = input.write_all(&input_data).await;
        drop(input);
        Ok::<_, anyhow::Error>(result)
    };
    let (write_result, stdout, stderr, status) = tokio::try_join!(
        write_input,
        read_pipe(output, MAX_RESPONSE, true),
        read_pipe(errors, MAX_DIAGNOSTICS, false),
        async { Ok(tree.wait_for_leader().await?) }
    )?;
    let diagnostic = String::from_utf8_lossy(&stderr).trim().to_owned();
    ensure!(status.success(), "本地插件退出 {status}: {diagnostic}");
    write_result.context("写入插件标准输入失败")?;
    Ok((stdout, diagnostic))
}

async fn read_pipe(
    mut pipe: impl AsyncRead + Unpin,
    limit: usize,
    reject_overflow: bool,
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        let read = pipe.read(&mut buffer).await?;
        if read == 0 {
            return Ok(bytes);
        }
        let keep = read.min(limit - bytes.len());
        if reject_overflow && keep < read {
            bail!("插件响应过大");
        }
        bytes.extend_from_slice(&buffer[..keep]);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::{SocketAddr, TcpListener},
        thread::{self, JoinHandle},
    };

    // A real loopback server verifies the wire contract without an account or a model.
    pub fn http_fixture(
        status: u16,
        response: &'static str,
    ) -> (SocketAddr, JoinHandle<(String, Vec<u8>)>) {
        http_fixture_with_gate(status, response, None)
    }

    pub fn http_fixture_with_gate(
        status: u16,
        response: &'static str,
        gate: Option<std::sync::mpsc::Receiver<()>>,
    ) -> (SocketAddr, JoinHandle<(String, Vec<u8>)>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let task = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&socket);
            let mut headers = String::new();
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                headers.push_str(&line);
            }
            let len = headers
                .lines()
                .find_map(|line| {
                    let (key, value) = line.split_once(':')?;
                    key.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap();
            let mut bytes = vec![0; len];
            reader.read_exact(&mut bytes).unwrap();
            if let Some(gate) = gate {
                gate.recv_timeout(Duration::from_secs(5)).unwrap();
            }
            write!(socket, "HTTP/1.1 {status} Response\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
            (headers, bytes)
        });
        (addr, task)
    }

    #[tokio::test]
    async fn http_wav_headers_bearer_and_unicode_result() {
        let (addr, server) = http_fixture(200, r#"{"text":"你好，世界"}"#);
        let api = Provider::http(
            format!("http://{addr}/dictate").parse().unwrap(),
            Some("test-token".into()),
        )
        .unwrap();
        let wav = b"RIFF-fixture".to_vec();
        let reply = api.transcribe(wav.clone()).await.unwrap();
        assert_eq!(reply.text, "你好，世界");
        let (head, body) = server.join().unwrap();
        assert!(head.starts_with("POST /dictate HTTP/1.1"));
        assert!(head
            .to_lowercase()
            .contains("authorization: bearer test-token"));
        assert!(head.to_lowercase().contains("content-type: audio/wav"));
        assert_eq!(body, wav);
    }

    #[tokio::test]
    async fn http_surfaces_error_and_malformed_success() {
        for (status, data, expected) in [(503, r#"{"error":"busy"}"#, "busy"), (200, "{}", "text")]
        {
            let (addr, server) = http_fixture(status, data);
            let api = Provider::http(format!("http://{addr}/").parse().unwrap(), None).unwrap();
            let err = api.transcribe(vec![0]).await.err().unwrap();
            assert!(err.to_string().contains(expected));
            server.join().unwrap();
        }
    }

    #[tokio::test]
    async fn command_drains_stdin_reads_stdout_and_captures_stderr() {
        #[cfg(unix)]
        let (program, args) = ("/bin/sh", vec!["-c", "count=$(wc -c); test \"$((count))\" = 150000 || exit 7; echo fixture >&2; echo '{\"text\":\"ok\"}'"]);
        #[cfg(windows)]
        let fixture_dir = tempfile::tempdir().unwrap();
        #[cfg(windows)]
        let script = fixture_dir.path().join("read-audio.cmd");
        #[cfg(windows)]
        let (program, args) = {
            // Use the system command interpreter without requiring PowerShell or a model.
            std::fs::write(&script, b"@echo off\r\nfind \"abcd\" >nul\r\nif errorlevel 1 exit /b 7\r\n1>&2 echo fixture\r\necho {\"text\":\"ok\"}\r\nexit /b 0\r\n").unwrap();
            ("cmd.exe", vec!["/d", "/q", "/c", script.to_str().unwrap()])
        };
        let provider = Provider::Command {
            program: program.into(),
            args: args.into_iter().map(String::from).collect(),
        };
        let output = provider.transcribe(b"abcd\n".repeat(30000)).await.unwrap();
        assert_eq!(output.text, "ok");
        assert_eq!(output.diagnostics, "fixture");
    }
}

#[cfg(test)]
mod process_tree_tests {
    use super::command;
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
        vec![
            "--exact".into(),
            format!("provider::process_tree_tests::{name}"),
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
        timeout(Duration::from_secs(10), command(&exe, &args, vec![]))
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
        let mut pending = Box::pin(command(&exe, &args, vec![]));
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
                async move { command(&exe, &helper_args("fixture_parent"), vec![]).await },
            );
        let addr = timeout(Duration::from_secs(10), ready(dir.path()))
            .await
            .unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_released(addr).await;
    }
}
