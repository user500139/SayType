use anyhow::{Context, Result};
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) fn user_data_dir() -> Result<PathBuf> {
    #[cfg(target_os = "macos")]
    let dir = PathBuf::from(env::var_os("HOME").context("缺少 HOME 环境变量")?)
        .join("Library/Application Support");
    #[cfg(windows)]
    let dir = PathBuf::from(env::var_os("LOCALAPPDATA").context("缺少 LOCALAPPDATA 环境变量")?);
    Ok(dir)
}

pub(crate) fn user_config_dir() -> Result<PathBuf> {
    Ok(user_data_dir()?.join("SayType"))
}

pub struct ShortcutClaim(File);

impl Drop for ShortcutClaim {
    fn drop(&mut self) {
        // Unlock immediately even if a concurrently spawning child still holds a duplicate fd.
        let _ = self.0.unlock();
    }
}

pub struct Storage {
    dir: PathBuf,
    log: File,
}

impl Storage {
    pub fn open() -> Result<Self> {
        #[cfg(target_os = "macos")]
        let dir =
            PathBuf::from(env::var_os("HOME").context("HOME 未设置")?).join("Library/Logs/SayType");
        #[cfg(windows)]
        let dir = PathBuf::from(env::var_os("LOCALAPPDATA").context("LOCALAPPDATA 未设置")?)
            .join("SayType/logs");
        Self::at(&dir)
    }

    pub fn at(dir: &Path) -> Result<Self> {
        fs::create_dir_all(dir)?;
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let log = options.open(dir.join("say-type.log"))?;
        Ok(Self {
            dir: dir.to_owned(),
            log,
        })
    }

    // Carbon permits multiple registrants for some system hotkeys. Keep one SayType
    // listener per combination; the OS releases the lock even after a crash.
    pub fn claim_shortcut(&self, id: u32) -> Result<ShortcutClaim> {
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.dir.join(format!("shortcut-{id}.lock")))?;
        lock.try_lock()
            .context("此快捷键已由另一个 SayType 进程使用，或无法锁定快捷键文件")?;
        Ok(ShortcutClaim(lock))
    }

    pub fn duplicate(&self) -> Result<Self> {
        Ok(Self {
            dir: self.dir.clone(),
            log: self.log.try_clone()?,
        })
    }

    pub fn log(&mut self, event: &str) {
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let event = event.replace(['\r', '\n'], " ");
        let _ = writeln!(
            self.log,
            "{}.{:03} {event}",
            time.as_secs(),
            time.subsec_millis()
        );
    }

    pub fn recover(&mut self, text: &str) -> Result<PathBuf> {
        let dir = self.dir.join("recovered");
        fs::create_dir_all(&dir)?;
        let mut file = tempfile::Builder::new()
            .prefix("dictation-")
            .suffix(".txt")
            .tempfile_in(dir)?;
        file.write_all(text.as_bytes())?;
        file.as_file().sync_data()?;
        let (_, path) = file.keep()?;
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shortcut_is_released_when_its_owner_exits() {
        let dir = tempfile::tempdir().unwrap();
        let first = Storage::at(dir.path()).unwrap();
        let second = Storage::at(dir.path()).unwrap();
        let held = first.claim_shortcut(123).unwrap();
        assert!(second.claim_shortcut(123).is_err());
        let _other_key = second.claim_shortcut(456).unwrap();
        drop(held);
        assert!(second.claim_shortcut(123).is_ok());
    }
}
