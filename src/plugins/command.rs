use super::MAX_RESPONSE;
use anyhow::{bail, ensure, Context, Result};
use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use std::process::{ExitStatus, Stdio};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
};

const MAX_DIAGNOSTICS: usize = 4096;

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

pub(crate) async fn run_command(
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
mod tests;
