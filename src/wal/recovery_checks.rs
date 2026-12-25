use super::*;

#[test]
fn preview_preserves_incomplete_tail_until_writer_open() {
    let dir = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let mut manager = LogManager::open(dir.path()).unwrap();
    manager.append(0, WalPayload::EndTxn).unwrap();
    let target = manager.last_lsn();
    let log = Arc::new(LogMutex::new(manager));
    LogManager::sync_durable_to(&log, target).unwrap();
    let path = log.lock().path().to_owned();
    drop(log);
    let end = LogManager::scan_replay_with_mode(dir.path(), WalReadMode::Strict)
        .unwrap()
        .end_offset;
    let mut file = OpenOptions::new().write(true).open(&path).unwrap();
    file.seek(SeekFrom::Start(end)).unwrap();
    file.write_all(b"incomplete frame").unwrap();
    file.set_len(end + 16).unwrap();
    file.sync_all().unwrap();
    drop(file);
    // Admission itself is non-destructive; only opening the admitted writer
    // trims the incomplete frame.
    let scan = LogManager::scan_replay(dir.path()).unwrap();
    assert_eq!(scan.next_lsn, target + 1);
    assert_eq!(fs::metadata(&path).unwrap().len(), end + 16);
    drop(scan);
    let reopened = LogManager::open(dir.path()).unwrap();
    assert_eq!(reopened.last_lsn(), target);
    assert_eq!(
        LogManager::scan_replay_with_mode(dir.path(), WalReadMode::Strict)
            .unwrap()
            .next_lsn,
        target + 1
    );
}

#[test]
fn reject_zero_and_middle_gap_before_modifying_segments() {
    let source = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let mut log = LogManager::open(source.path()).unwrap();
    log.set_max_segment_bytes(512);
    for _ in 0..100 {
        log.append(0, WalPayload::EndTxn).unwrap();
    }
    let last = log.last_lsn();
    let log = Arc::new(LogMutex::new(log));
    LogManager::sync_durable_to(&log, last).unwrap();
    crate::storage::control::Control::finish_initialization(source.path()).unwrap();
    drop(log);
    let segments = discover_segments(&source.path().join("system/wal")).unwrap();
    assert!(segments.len() > 3);
    assert!(!source.path().join("system/wal-durability.v1").exists());
    let control = fs::read(source.path().join(crate::storage::control::PATH)).unwrap();
    assert_eq!(&control[24..40], &[0; 16]);
    assert_eq!(
        LogManager::scan_replay_with_mode(source.path(), WalReadMode::Strict)
            .unwrap()
            .next_lsn,
        last + 1
    );
    for damage in ["middle", "zero"] {
        let target = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
        fs::create_dir_all(target.path().join("system/wal")).unwrap();
        {
            let name = crate::storage::control::PATH;
            fs::copy(source.path().join(name), target.path().join(name)).unwrap();
        }
        for (_, path) in &segments {
            fs::copy(
                path,
                target
                    .path()
                    .join("system/wal")
                    .join(path.file_name().unwrap()),
            )
            .unwrap();
        }
        // A rotation may leave a valid empty active segment. Damage the
        // last segment containing acknowledged records, not that spare.
        let copied: Vec<_> = segments
            .iter()
            .filter(|(id, path)| {
                !scan_segment_inner_with_mode(path, *id, false, WalReadMode::Strict)
                    .unwrap()
                    .records
                    .is_empty()
            })
            .map(|(_, path)| {
                target
                    .path()
                    .join("system/wal")
                    .join(path.file_name().unwrap())
            })
            .collect();
        match damage {
            "middle" => {
                fs::remove_file(&copied[copied.len() / 2]).unwrap();
            }
            "zero" => {
                fs::write(copied.last().unwrap(), []).unwrap();
            }
            _ => unreachable!(),
        }
        let before: Vec<_> = copied.iter().map(|p| fs::read(p).ok()).collect();
        assert!(
            LogManager::scan_replay(target.path()).is_err(),
            "accepted {damage}"
        );
        let after: Vec<_> = copied.iter().map(|p| fs::read(p).ok()).collect();
        assert_eq!(before, after, "rejected {damage} modified WAL");
    }
}
