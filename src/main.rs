mod app;
mod audio;
mod config;
mod platform;
mod plugins;
mod session;
mod shortcut;
mod storage;
#[cfg(test)]
mod test_support;
mod transcription;
mod translation;

use anyhow::bail;
use std::{env, path::PathBuf, process::ExitCode};
use storage::Storage;

const USAGE: &str = "say-type [--config <config.json>]";

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.len() == 1 && (args[0] == "--help" || args[0] == "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if args.len() == 1 && args[0] == "--version" {
        println!("say-type {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    let Ok(mut storage) = Storage::open() else {
        return ExitCode::FAILURE;
    };
    let result = (|| {
        let path = match args.as_slice() {
            [] => storage::user_config_dir()?.join("config.json"),
            [flag, path] if flag == "--config" => PathBuf::from(path),
            _ => bail!("用法: {USAGE}"),
        };
        let config = config::Config::load(&path)?;
        app::run(config, &mut storage)
    })();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            storage.log(&format!("启动或运行失败: {e:#}"));
            ExitCode::FAILURE
        }
    }
}
