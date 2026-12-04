use super::*;
use crate::storage::Storage;

fn days(n: u64) -> Duration {
    Duration::from_secs(n * DAY)
}

fn put(path: &Path, bytes: &[u8], modified: SystemTime) {
    let mut file = File::create(path).unwrap();
    file.write_all(bytes).unwrap();
    file.set_modified(modified).unwrap();
}

#[test]
fn startup_rotates_and_prunes_mixed_legacy_logs_and_only_owned_recoveries() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let now = SystemTime::now();
    let yesterday = now - days(1);
    let recent = (now - days(6))
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let oldest = (now - days(7))
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let history = format!("{oldest}.000 expired\n{recent}.111 keep\n");
    put(&dir.join(ACTIVE), history.as_bytes(), yesterday);
    fs::write(dir.join(REWRITE_TEMP), "interrupted rewrite").unwrap();
    let expired_archive = dir.join(format!("say-type-{}.0.log", date(now - days(7))));
    fs::write(&expired_archive, "expired").unwrap();
    let recovered = dir.join("recovered");
    fs::create_dir(&recovered).unwrap();
    for (name, age) in [
        ("dictation-Ab1234.txt", 7),
        ("dictation-New123.txt", 6),
        ("dictation-my-note.txt", 31),
        ("notes.txt", 31),
    ] {
        put(&recovered.join(name), b"text", now - days(age));
    }
    let lock = dir.join("shortcut-123.lock");
    put(&lock, b"", now - days(30));
    let mut storage = Storage::at(dir).unwrap();
    storage.log("new event");
    assert!(fs::read_to_string(dir.join(ACTIVE))
        .unwrap()
        .contains("new event"));
    let archive = dir.join(format!("say-type-{}.0.log", date(yesterday)));
    assert_eq!(
        fs::read_to_string(archive).unwrap(),
        format!("{recent}.111 keep\n")
    );
    assert!(!expired_archive.exists());
    assert!(!dir.join(REWRITE_TEMP).exists());
    assert!(!recovered.join("dictation-Ab1234.txt").exists());
    for name in ["dictation-New123.txt", "dictation-my-note.txt", "notes.txt"] {
        assert!(recovered.join(name).exists());
    }
    assert!(lock.exists());
}

#[test]
fn idle_instance_sweeps_once_per_day_and_observes_recovery_mtime() {
    let tmp = tempfile::tempdir().unwrap();
    let mut storage = Storage::at(tmp.path()).unwrap();
    let now = SystemTime::now();
    let path = storage.recover("draft").unwrap();
    let next = now + days(1);
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(now - days(7))
        .unwrap();
    storage.maintain_if_due(now);
    assert!(path.exists());
    storage.maintain_if_due(next);
    assert!(!path.exists());
    let fresh = storage.recover("edited").unwrap();
    File::options()
        .write(true)
        .open(&fresh)
        .unwrap()
        .set_modified(next - days(7) + Duration::from_secs(1))
        .unwrap();
    maintain(tmp.path(), next).unwrap();
    assert!(fresh.exists());
}

#[test]
fn size_rotation_and_concurrent_writers_preserve_newest_complete_events() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut builders = Vec::new();
    for writer in 0..3 {
        let mut storage = Storage::at(dir).unwrap();
        builders.push(std::thread::spawn(move || {
            let padding = "x".repeat(130_000);
            for index in 0..32 {
                storage.log(&format!("event-{writer}-{index} {padding}"));
            }
        }));
    }
    for thread in builders {
        thread.join().unwrap();
    }
    let mut segments = archives(dir).unwrap();
    segments.sort_unstable_by_key(|a| a.part);
    assert!(
        segments[0].part > 0,
        "the oldest full segments should be gone"
    );
    let mut seen = std::collections::HashSet::new();
    let mut bytes = 0;
    for path in segments
        .into_iter()
        .map(|a| a.path)
        .chain(Some(dir.join(ACTIVE)))
    {
        let contents = fs::read_to_string(path).unwrap();
        bytes += contents.len() as u64;
        for line in contents.lines() {
            let fields = line.split_whitespace().collect::<Vec<_>>();
            assert_eq!(fields.len(), 3);
            assert_eq!(fields[2].len(), 130_000);
            assert!(seen.insert(fields[1].to_owned()));
        }
    }
    assert!(bytes <= TOTAL_BYTES);
    assert!(seen.len() >= 72, "recent segments should survive eviction");
    for writer in 0..3 {
        assert!(seen.contains(&format!("event-{writer}-31")));
    }
}

#[cfg(unix)]
#[test]
fn cleanup_skips_symlinked_recoveries_and_directories() {
    use std::os::unix::fs::symlink;

    let tmp = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let file = outside.path().join("dictation-Ab1234.txt");
    put(&file, b"keep", SystemTime::now() - days(9));
    let recovered = tmp.path().join("recovered");
    symlink(outside.path(), &recovered).unwrap();
    Storage::at(tmp.path()).unwrap();
    assert!(file.exists());
    fs::remove_file(&recovered).unwrap();
    fs::create_dir(&recovered).unwrap();
    symlink(&file, recovered.join("dictation-Ab1234.txt")).unwrap();
    Storage::at(tmp.path()).unwrap();
    assert!(recovered.join("dictation-Ab1234.txt").is_symlink());
}

#[test]
fn upgrading_an_oversized_legacy_log_retains_recent_whole_lines() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let now = SystemTime::now();
    let seconds = now.duration_since(UNIX_EPOCH).unwrap().as_secs();
    let path = dir.join(ACTIVE);
    let mut file = File::create(&path).unwrap();
    let row = "z".repeat(100_000);
    for n in 0..120 {
        writeln!(file, "{seconds}.123 {n} {row}").unwrap();
    }
    drop(file);
    let mut storage = Storage::at(dir).unwrap();
    storage.log("after upgrade");
    let segments = archives(dir).unwrap();
    let bytes = segments.iter().map(|a| a.bytes).sum::<u64>() + path.metadata().unwrap().len();
    assert!(bytes <= TOTAL_BYTES);
    assert_eq!(segments.len(), 1);
    let archive = fs::read_to_string(&segments[0].path).unwrap();
    assert!(archive.len() > 8 * 1024 * 1024);
    assert!(archive
        .lines()
        .all(|line| line.starts_with(&format!("{seconds}.123 "))));
    assert!(archive.ends_with(&format!("{seconds}.123 119 {row}\n")));
}
