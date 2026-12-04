use chrono::{DateTime, NaiveDate, Utc};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(super) const DAY: u64 = 86_400;
const KEEP_DAYS: u64 = 7;
const TOTAL_BYTES: u64 = 10 * 1024 * 1024;
const SEGMENT_BYTES: u64 = 1024 * 1024;
const ACTIVE: &str = "say-type.log";
const REWRITE_TEMP: &str = ".say-type-retention.tmp";
pub(super) const RECOVERY_ID_LEN: usize = 6;

pub(super) fn day_number(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        / DAY
}

fn date(time: SystemTime) -> NaiveDate {
    DateTime::<Utc>::from(time).date_naive()
}

// Lock a stable file and open the active log by name for each write. An open
// handle to yesterday's log would continue writing to the archive after rename.
fn lock(dir: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("logs.lock"))?;
    file.lock()?;
    Ok(file)
}

fn active(dir: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(dir.join(ACTIVE))
}

struct Archive {
    day: NaiveDate,
    part: u32,
    path: PathBuf,
    bytes: u64,
}

fn archive_id(name: &str) -> Option<(NaiveDate, u32)> {
    let (day, part) = name
        .strip_prefix("say-type-")?
        .strip_suffix(".log")?
        .split_once('.')?;
    let date = NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()?;
    let number = part.parse::<u32>().ok()?;
    (date.to_string() == day && number.to_string() == part).then_some((date, number))
}

fn archives(dir: &Path) -> io::Result<Vec<Archive>> {
    let mut archives = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        // With the directory lock held, this can only be an interrupted rewrite.
        if name == REWRITE_TEMP && entry.file_type()?.is_file() {
            fs::remove_file(entry.path())?;
            continue;
        }
        let Some((day, part)) = archive_id(&name.to_string_lossy()) else {
            continue;
        };
        if entry.file_type()?.is_file() {
            archives.push(Archive {
                day,
                part,
                bytes: entry.metadata()?.len(),
                path: entry.path(),
            });
        }
    }
    Ok(archives)
}

fn rotate(dir: &Path, day: NaiveDate, bytes: u64, archives: &mut Vec<Archive>) -> io::Result<()> {
    let last_part = archives
        .iter()
        .filter(|a| a.day == day)
        .map(|a| a.part)
        .max();
    let mut next = last_part.map_or(Some(0), |n| n.checked_add(1));
    while let Some(part) = next {
        let path = dir.join(format!("say-type-{day}.{part}.log"));
        match path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::rename(dir.join(ACTIVE), &path)?;
                archives.push(Archive {
                    day,
                    part,
                    bytes,
                    path,
                });
                return Ok(());
            }
            Ok(_) => next = part.checked_add(1),
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("日志归档序号已用尽"))
}

// Called under the directory lock, before appending the new record.
fn prepare(dir: &Path, now: SystemTime, incoming: u64, sweep: bool) -> io::Result<File> {
    let today = date(now);
    let oldest = today - chrono::Days::new(KEEP_DAYS - 1);
    let path = dir.join(ACTIVE);
    let mut archives = archives(dir)?;
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => {
            let last_day = date(meta.modified()?);
            if last_day < oldest {
                fs::remove_file(&path)?;
            } else if meta.len() > 0
                && (last_day != today || meta.len().saturating_add(incoming) > SEGMENT_BYTES)
            {
                rotate(dir, last_day, meta.len(), &mut archives)?;
            } else if sweep {
                trim_old_records(&path, now, TOTAL_BYTES)?;
            }
        }
        Ok(_) => return Err(io::Error::other("运行日志必须是普通文件")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let file = active(dir)?;
    let mut total = file.metadata()?.len() + incoming;
    archives.sort_unstable_by_key(|a| (a.day, a.part));
    // Keep a contiguous history, starting with the newest archive.
    for archive in archives.into_iter().rev() {
        let remaining = TOTAL_BYTES.saturating_sub(total);
        if archive.day < oldest || remaining == 0 {
            fs::remove_file(archive.path)?;
            continue;
        }
        let bytes = if archive.bytes > SEGMENT_BYTES && archive.bytes > remaining {
            // Legacy logs can be larger than all new segments combined. Keep
            // the newest whole records and leave space for the growing segment.
            let limit = remaining / SEGMENT_BYTES * SEGMENT_BYTES;
            trim_old_records(&archive.path, now, limit)?
        } else if sweep {
            trim_old_records(&archive.path, now, TOTAL_BYTES)?
        } else {
            archive.bytes
        };
        total += bytes;
        if bytes == 0 || total > TOTAL_BYTES {
            fs::remove_file(archive.path)?;
        }
    }
    Ok(file)
}

// Older releases wrote many days into one file. A recent mtime alone cannot
// tell whether that file still contains expired dictations' diagnostic records.
fn trim_old_records(path: &Path, now: SystemTime, limit: u64) -> io::Result<u64> {
    let mut file = File::open(path)?;
    let meta = file.metadata()?;
    let excess = meta.len().saturating_sub(limit);
    file.seek(SeekFrom::Start(excess.saturating_sub(1)))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let mut rows = bytes.split_inclusive(|b| *b == b'\n');
    if excess > 0 {
        rows.next();
    }
    let oldest_day = day_number(now).saturating_sub(KEEP_DAYS - 1);
    let mut retained = Vec::new();
    for row in rows {
        let timestamp = row
            .split(|b| *b == b'.')
            .next()
            .and_then(|s| std::str::from_utf8(s).ok())
            .and_then(|s| s.parse::<u64>().ok());
        if timestamp.is_none_or(|secs| secs / DAY >= oldest_day) {
            retained.extend_from_slice(row);
        }
    }
    if retained.len() as u64 != meta.len() {
        let mut tmp = tempfile::Builder::new()
            .prefix(REWRITE_TEMP)
            .rand_bytes(0)
            .tempfile_in(path.parent().unwrap())?;
        tmp.write_all(&retained)?;
        tmp.as_file().set_modified(meta.modified()?)?;
        tmp.as_file().sync_all()?;
        drop(file);
        tmp.persist(path)?;
    }
    Ok(retained.len() as u64)
}

pub(super) fn append(dir: &Path, event: &str) -> io::Result<()> {
    let _lock = lock(dir)?;
    let now = SystemTime::now();
    let elapsed = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let mut record = format!(
        "{}.{:03} {}",
        elapsed.as_secs(),
        elapsed.subsec_millis(),
        event.replace(['\r', '\n'], " ")
    );
    record.truncate(record.floor_char_boundary(SEGMENT_BYTES as usize - 1));
    record.push('\n');
    prepare(dir, now, record.len() as u64, false)?.write_all(record.as_bytes())
}

pub(super) fn maintain(dir: &Path, now: SystemTime) -> io::Result<()> {
    let _lock = lock(dir)?;
    let logs = prepare(dir, now, 0, true).map(drop);
    let recovery = clean_recoveries(&dir.join("recovered"), now);
    logs.and(recovery)
}

fn clean_recoveries(recovered: &Path, now: SystemTime) -> io::Result<()> {
    match recovered.symlink_metadata() {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    }
    let mut result = Ok(());
    for entry in fs::read_dir(recovered)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|s| s.strip_prefix("dictation-"))
            .and_then(|s| s.strip_suffix(".txt"))
        else {
            continue;
        };
        if id.len() == RECOVERY_ID_LEN
            && id.bytes().all(|b| b.is_ascii_alphanumeric())
            && entry.file_type()?.is_file()
        {
            let age = now
                .duration_since(entry.metadata()?.modified()?)
                .unwrap_or_default();
            if age >= Duration::from_secs(KEEP_DAYS * DAY) {
                if let Err(error) = fs::remove_file(entry.path()) {
                    if error.kind() != io::ErrorKind::NotFound {
                        result = Err(error);
                    }
                }
            }
        }
    }
    result
}

#[cfg(test)]
mod tests;
