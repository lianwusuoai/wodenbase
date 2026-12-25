//! Repository binding, recovery planning and command boundary regressions.
use super::*;
use crate::backup::{
    coordinator::Job,
    management, plan,
    repository::{Publication, Repository},
    restore::{restore, Target},
};

fn archive(f: &Fixture, path: &Path, value: i32) -> Job {
    f.source
        .execute(&format!("UPDATE t SET v={value} WHERE id=1"))
        .unwrap();
    Fixture::wait(&f.coordinator, f.coordinator.backup_wal(path).unwrap())
}

fn assert_value(path: &Path, value: i64) {
    let reader = StorageQueryEngine::open(path).unwrap();
    let QueryResponse::ResultSet(rows) = reader.execute("SELECT v FROM t WHERE id=1").unwrap()
    else {
        panic!("expected rows")
    };
    assert_eq!(rows.rows[0][0], Value::Int(value));
    reader.shutdown().unwrap();
}

#[test]
fn bound_repository_must_survive_missing_empty_and_replaced_mounts() {
    let f = Fixture::new();
    let c = &f.coordinator;
    let parked = f.repository.with_file_name("unmounted");
    let before = c.control.lock().unwrap().clone().unwrap();
    fs::rename(&f.repository, &parked).unwrap();
    let reject = || {
        let job = Fixture::terminal(c, c.backup(&f.repository).unwrap());
        assert_eq!(job.state, "FAILED", "{job:?}");
        assert!(c
            .configure(&f.repository, Policy::Manual, false, None)
            .is_err());
        let now = c.control.lock().unwrap().clone().unwrap();
        assert_eq!(
            (now.stream_id, now.cursor, now.position),
            (
                before.stream_id.clone(),
                before.cursor,
                before.position.clone()
            )
        );
        assert!(f
            .source
            .db_handle()
            .capture
            .leases()
            .contains_key("archive"));
    };
    reject();
    assert!(!f.repository.exists());
    fs::create_dir(&f.repository).unwrap();
    reject();
    assert_eq!(fs::read_dir(&f.repository).unwrap().count(), 0);
    fs::remove_dir(&f.repository).unwrap();
    let replacement = Repository::init(&f.repository, None, None).unwrap();
    reject();
    assert_eq!(replacement.position().unwrap().generation, 0);
    let other = f.repository.with_file_name("other");
    fs::rename(&f.repository, &other).unwrap();
    Fixture::wait(c, c.backup(&other).unwrap());
    fs::rename(parked, &f.repository).unwrap();
    c.configure(&f.repository, Policy::Manual, false, None)
        .unwrap();
    archive(&f, &f.repository, 22);
}

#[test]
fn imported_copy_requires_explicit_rebinding_and_a_new_stream() {
    let f = Fixture::new();
    let c = &f.coordinator;
    let copy = f.repository.with_file_name("copy");
    let bundle = f.root.path().join("copy.bundle");
    management::export(
        &f.repository,
        Some(&f.base),
        None,
        Target::Latest,
        &bundle,
        None,
    )
    .unwrap();
    management::import(&copy, &bundle, None).unwrap();
    let old = c.control.lock().unwrap().clone().unwrap();
    let rejected = Fixture::terminal(c, c.backup(&copy).unwrap());
    assert_eq!(rejected.state, "FAILED");
    archive(&f, &f.repository, 21);
    Fixture::wait(
        c,
        c.configure(&f.repository, Policy::Disabled, false, None)
            .unwrap()
            .unwrap(),
    );
    c.configure(&copy, Policy::Manual, false, None).unwrap();
    let state = c.control.lock().unwrap().clone().unwrap();
    assert_eq!(state.repository.local().unwrap(), copy);
    assert_eq!(state.repository_id, old.repository_id);
    assert!(state.stream_id.is_none());
    let base = Fixture::wait(c, c.backup(&copy).unwrap()).base_id.unwrap();
    assert!(c.backup_wal(&f.repository).is_err());
    archive(&f, &copy, 42);
    assert_ne!(
        c.control.lock().unwrap().as_ref().unwrap().stream_id,
        old.stream_id
    );
    let dest = f.root.path().join("recovered");
    restore(&copy, Some(&base), None, Target::Latest, &dest, None, false).unwrap();
    assert_value(&dest, 42);
}

#[cfg(unix)]
#[test]
fn private_restore_from_read_only_media_is_writable_without_changing_source() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    archive(&f, &f.repository, 35);
    let root = f.repository.join("bases").join(&f.base).join("data");
    let files = native::inspect(&root).unwrap().unwrap().manifest.files;
    for file in &files {
        fs::set_permissions(root.join(&file.path), fs::Permissions::from_mode(0o444)).unwrap();
    }
    for (target, value, writable) in [(Target::Base, 10, false), (Target::Latest, 35, true)] {
        let dest = f.root.path().join(format!("recovered-{value}"));
        restore(
            &f.repository,
            Some(&f.base),
            None,
            target,
            &dest,
            None,
            writable,
        )
        .unwrap();
        assert_value(&dest, value);
    }
    native::verify(&root).unwrap();
    for file in files {
        assert_eq!(
            fs::metadata(root.join(file.path))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o444
        );
    }
}

#[test]
fn covered_time_requires_only_the_proven_wal_prefix() {
    let f = Fixture::new();
    let first = archive(&f, &f.repository, 20);
    let second = archive(&f, &f.repository, 30);
    let repo = Repository::open(&f.repository, None).unwrap();
    let mut chunks = BTreeMap::new();
    repo.visit_live(&repo.position().unwrap(), |_, event| {
        if let Publication::Range { range } = event {
            chunks.insert(
                range.last_lsn,
                f.repository.join("blobs/plain").join(&range.chunks[0].hash),
            );
        }
        Ok(())
    })
    .unwrap();
    fs::remove_file(&chunks[&second.durable_through_lsn]).unwrap();
    let dest = f.root.path().join("point");
    let preflight = |t| {
        plan::preflight(
            &f.repository,
            Some(&f.base),
            None,
            Target::Time(t),
            &dest,
            None,
        )
    };
    let time = first.covered_time;
    let plan = preflight(time).unwrap();
    assert_eq!(plan.actual_source_lsn, first.durable_through_lsn);
    assert_eq!(plan.dependency_ranges, 1);
    assert!(preflight(time - 1).is_ok());
    assert!(preflight(time + 1).is_err());
    let bundle = f.root.path().join("prefix.bundle");
    management::export(
        &f.repository,
        Some(&f.base),
        None,
        Target::Time(time),
        &bundle,
        None,
    )
    .unwrap();
    let copy = f.repository.with_file_name("prefix");
    management::import(&copy, &bundle, None).unwrap();
    for (i, path) in [&f.repository, &copy].into_iter().enumerate() {
        let dest = f.root.path().join(format!("point-{i}"));
        let report = restore(
            path,
            Some(&f.base),
            None,
            Target::Time(time),
            &dest,
            None,
            false,
        )
        .unwrap();
        assert_eq!(report.restored_source_lsn, first.durable_through_lsn);
        assert_value(&dest, 20);
    }
    fs::remove_file(&chunks[&first.durable_through_lsn]).unwrap();
    assert!(preflight(time).is_err());
    assert!(restore(
        &f.repository,
        Some(&f.base),
        None,
        Target::Time(time),
        &dest,
        None,
        false
    )
    .is_err());
    let output = f.root.path().join("broken.bundle");
    assert!(management::export(
        &f.repository,
        Some(&f.base),
        None,
        Target::Time(time),
        &output,
        None
    )
    .is_err());
    assert!(!output.exists());
}

#[test]
fn idle_time_fence_does_not_require_later_wal() {
    let f = Fixture::new();
    let idle = Fixture::wait(
        &f.coordinator,
        f.coordinator.backup_wal(&f.repository).unwrap(),
    );
    archive(&f, &f.repository, 25);
    let dest = f.root.path().join("idle");
    let plan = plan::preflight(
        &f.repository,
        Some(&f.base),
        None,
        Target::Time(idle.covered_time),
        &dest,
        None,
    )
    .unwrap();
    assert_eq!(plan.actual_source_lsn, idle.durable_through_lsn);
    assert_eq!(plan.dependency_ranges, 0);
    assert_eq!(plan.wal_frames, 0);
}

#[test]
fn offline_discard_is_published_when_repository_returns_before_reconfiguration() {
    let f = Fixture::new();
    let c = &f.coordinator;
    let receipt = archive(&f, &f.repository, 21);
    f.source.execute("UPDATE t SET v=30 WHERE id=1").unwrap();
    let parked = f.repository.with_file_name("offline");
    fs::rename(&f.repository, &parked).unwrap();
    c.configure(&f.repository, Policy::Disabled, true, None)
        .unwrap();
    assert!(
        c.control
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .close_publication_pending
    );
    fs::rename(parked, &f.repository).unwrap();
    c.configure(&f.repository, Policy::Manual, false, None)
        .unwrap();
    let QueryResponse::ResultSet(status) = f.source.execute("SHOW WB BACKUP STATUS").unwrap()
    else {
        panic!("expected rows")
    };
    for (name, value) in [
        ("Lifecycle", "WAITING_BASE"),
        ("QUERY_READY", "true"),
        ("CONTINUATION_READY", "false"),
    ] {
        assert!(
            status
                .rows
                .iter()
                .any(|row| row[0] == Value::String(name.into())
                    && row[1] == Value::String(value.into())),
            "{name}"
        );
    }
    Fixture::wait(c, c.backup(&f.repository).unwrap());
    let repo = Repository::open(&f.repository, None).unwrap();
    let mut closes = Vec::new();
    repo.visit_live(&repo.position().unwrap(), |_, event| {
        if let Publication::Close { lsn, discarded, .. } = event {
            closes.push((lsn, discarded));
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(closes, vec![(receipt.durable_through_lsn, true)]);
}

#[test]
fn offline_discard_can_switch_without_claiming_the_abandoned_tail() {
    let f = Fixture::new();
    let c = &f.coordinator;
    archive(&f, &f.repository, 21);
    f.source.execute("UPDATE t SET v=30 WHERE id=1").unwrap();
    let parked = f.repository.with_file_name("offline");
    fs::rename(&f.repository, &parked).unwrap();
    c.configure(&f.repository, Policy::Disabled, true, None)
        .unwrap();
    assert!(
        c.control
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .close_publication_pending
    );
    let other = f.repository.with_file_name("another");
    c.configure(&other, Policy::Manual, false, None).unwrap();
    {
        let guard = c.control.lock().unwrap();
        let state = guard.as_ref().unwrap();
        assert_eq!(state.lifecycle, "WAITING_BASE");
        assert_eq!(state.cursor, 0);
        assert_eq!(state.covered_time, 0);
        assert!(state.stream_id.is_none());
        assert!(!state.close_publication_pending);
    }
    let base = Fixture::wait(c, c.backup(&other).unwrap()).base_id.unwrap();
    let old_dest = f.root.path().join("old-recovery-window");
    restore(
        &parked,
        Some(&f.base),
        None,
        Target::Latest,
        &old_dest,
        None,
        false,
    )
    .unwrap();
    assert_value(&old_dest, 21);
    let new_dest = f.root.path().join("replacement-window");
    restore(
        &other,
        Some(&base),
        None,
        Target::Latest,
        &new_dest,
        None,
        false,
    )
    .unwrap();
    assert_value(&new_dest, 30);
}

#[test]
fn preflight_counts_prepared_branches_at_the_target() {
    let f = Fixture::new();
    let prepare = |id| {
        let mut session = crate::engine::SessionContext::default();
        for sql in [
            format!("XA START 'branch{id}'"),
            format!("INSERT INTO t VALUES({id},{id})"),
            format!("XA END 'branch{id}'"),
            format!("XA PREPARE 'branch{id}'"),
        ] {
            f.source.execute_with_session(&mut session, &sql).unwrap();
        }
    };
    prepare(2);
    let first = Fixture::wait(
        &f.coordinator,
        f.coordinator.backup_wal(&f.repository).unwrap(),
    );
    let base = Fixture::wait(&f.coordinator, f.coordinator.backup(&f.repository).unwrap())
        .base_id
        .unwrap();
    prepare(3);
    let second = Fixture::wait(
        &f.coordinator,
        f.coordinator.backup_wal(&f.repository).unwrap(),
    );
    f.source.execute("XA COMMIT 'branch2'").unwrap();
    f.source.execute("XA ROLLBACK 'branch3'").unwrap();
    let third = Fixture::wait(
        &f.coordinator,
        f.coordinator.backup_wal(&f.repository).unwrap(),
    );
    for (base, receipt, count) in [(&f.base, first, 1), (&base, second, 2), (&base, third, 0)] {
        let dest = f.root.path().join(format!("xa-{count}"));
        let target = Target::Lsn(receipt.durable_through_lsn);
        let plan = plan::preflight(&f.repository, Some(base), None, target, &dest, None).unwrap();
        let report = restore(&f.repository, Some(base), None, target, &dest, None, false).unwrap();
        assert_eq!(report.prepared_xa, count);
        assert_eq!(plan.prepared_xa, count);
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn low_disk_allows_only_read_only_backup_commands() {
    let root = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let db = root.path().join("source");
    let repo = root.path().join("repo");
    Repository::init(&repo, None, None).unwrap();
    let source = StorageQueryEngine::open(&db).unwrap();
    source.shutdown().unwrap();
    drop(source);
    std::env::set_var("WB_DISK_RECOVERY_RESERVE_BYTES", "4194304");
    std::env::set_var("WB_DISK_WRITE_MIN_FREE_BYTES", "1099511627776");
    let source = StorageQueryEngine::open(&db).unwrap();
    assert!(source.db_handle().check_disk_write().is_err());
    for query in [
        "SHOW WB BACKUP STATUS".into(),
        "SHOW WB BACKUP JOBS".into(),
        format!("SHOW WB BACKUPS FROM 'file://{}'", repo.display()),
    ] {
        source.execute(&query).unwrap();
    }
    assert!(!db.join("system/backup-control").exists());
    for query in ["BACKUP DATABASE TO", "BACKUP WAL TO", "ALTER WB BACKUP TO"] {
        let suffix = if query.starts_with("ALTER") {
            " SET WAL_ARCHIVE=MANUAL"
        } else {
            ""
        };
        let error = source
            .execute(&format!("{query} 'file://{}'{suffix}", repo.display()))
            .unwrap_err();
        assert_eq!(error.code(), 3675);
    }
    source.shutdown().unwrap();
}

#[test]
fn drill_uses_verified_catalog_despite_a_concurrent_archive() {
    let f = Fixture::new();
    let first = archive(&f, &f.repository, 19);
    f.source.execute("UPDATE t SET v=26 WHERE id=1").unwrap();
    let c = f.coordinator.clone();
    let repo = f.repository.clone();
    crate::backup::faults::install("blob_read", &f.repository, move || {
        Fixture::wait(&c, c.backup_wal(&repo)?);
        Ok(())
    });
    crate::backup::cli::run(vec![
        "verify".into(),
        "--repository".into(),
        f.repository.display().to_string(),
        "--recover-check".into(),
        "--work-dir".into(),
        f.root.path().join("work").display().to_string(),
        "--record".into(),
    ])
    .unwrap();
    let records = crate::backup::diagnostics::latest(&f.repository).unwrap();
    let drill = &records["RECOVERY_DRILL"];
    assert_eq!(drill["stale"], true);
    assert_eq!(drill["catalog"]["generation"], first.catalog_generation);
    assert_eq!(
        drill["scope"]["restored_source_lsn"],
        first.durable_through_lsn
    );
    assert_eq!(drill["scope"]["base_id"], f.base);
    assert_eq!(drill["scope"]["source_time"], first.covered_time);
}

#[test]
fn init_validates_key_identifier_before_installation() {
    let root = tempfile::tempdir_in(crate::util::file::test_temp_dir()).unwrap();
    let key = root.path().join("fixture");
    fs::write(&key, "42".repeat(32)).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    }
    for size in [127, 128] {
        let path = root.path().join(size.to_string());
        let id = "a".repeat(size);
        let repo = Repository::init(&path, Some(&id), Some(&key)).unwrap();
        assert_eq!(
            Repository::init(&path, Some(&id), Some(&key))
                .unwrap()
                .header
                .id,
            repo.header.id
        );
        Repository::open(&path, Some(&key)).unwrap();
    }
    let invalid = root.path().join("invalid");
    for id in ["a".repeat(129), "PlAiN".into()] {
        assert!(Repository::init(&invalid, Some(&id), Some(&key)).is_err());
        assert!(!invalid.exists());
    }
}

#[test]
fn isolated_spool_boundary() {
    let Some(root) = std::env::var_os("WB_TEST_BACKUP_BOUNDARY") else {
        return;
    };
    let root = PathBuf::from(root);
    let repo = root.join("repository");
    let base = fs::read_to_string(root.join("base-id")).unwrap();
    let accept = std::env::var("WB_TEST_ACCEPT").unwrap() == "yes";
    let check = |result: Result<(), QueryError>| {
        if accept {
            result.unwrap();
        } else {
            let error = result.unwrap_err();
            assert!(error_detail(&error).contains("spool budget"), "{error:?}");
        }
    };
    if std::env::var("WB_TEST_OPERATION").unwrap() == "export" {
        let output = root.join("limited.bundle");
        check(
            management::export(&repo, Some(&base), None, Target::Base, &output, None).map(|_| ()),
        );
        assert_eq!(output.exists(), accept);
        if accept {
            management::import(&root.join("imported"), &output, None).unwrap();
        }
    } else {
        let dest = root.join("image");
        let mut args = vec![
            "restore".into(),
            "--repository".into(),
            repo.display().to_string(),
            "--data-dir".into(),
            dest.display().to_string(),
            "--base".into(),
            base,
            "--resume".into(),
            "--dry-run".into(),
        ];
        check(crate::backup::cli::run(args.clone()));
        assert!(!dest.exists());
        args.pop();
        check(crate::backup::cli::run(args));
        assert_eq!(dest.exists(), accept);
    }
}

fn spool_boundary(operation: &str, shortfalls: &[u64]) {
    let f = Fixture::new();
    f.source
        .execute("CREATE TABLE padding(id INT PRIMARY KEY,p LONGBLOB)")
        .unwrap();
    f.source
        .execute(&format!(
            "INSERT INTO padding VALUES {}",
            (0..320)
                .map(|id| format!("({id},REPEAT('x',16384))"))
                .collect::<Vec<_>>()
                .join(",")
        ))
        .unwrap();
    let base = Fixture::wait(&f.coordinator, f.coordinator.backup(&f.repository).unwrap())
        .base_id
        .unwrap();
    let root = f.repository.parent().unwrap();
    fs::write(root.join("base-id"), &base).unwrap();
    let size = if operation == "export" {
        let output = root.join("ref.bundle");
        management::export(
            &f.repository,
            Some(&base),
            None,
            Target::Base,
            &output,
            None,
        )
        .unwrap();
        fs::metadata(output).unwrap().len()
    } else {
        plan::preflight(
            &f.repository,
            Some(&base),
            None,
            Target::Base,
            &root.join("image"),
            None,
        )
        .unwrap()
        .base_bytes
            * 2
    };
    for shortfall in shortfalls {
        let limit = size - shortfall;
        assert!(limit >= 4 << 20);
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "backup::followup_tests::review_tests::isolated_spool_boundary",
                "--nocapture",
            ])
            .env("WB_TEST_BACKUP_BOUNDARY", root)
            .env("WB_TEST_OPERATION", operation)
            .env("WB_TEST_ACCEPT", if *shortfall == 0 { "yes" } else { "no" })
            .env("WB_BACKUP_SPOOL_LIMIT_BYTES", limit.to_string())
            .status()
            .unwrap();
        assert!(
            status.success(),
            "operation={operation}, size={size}, shortfall={shortfall}"
        );
    }
}

#[test]
fn resume_preflight_and_restore_agree_on_cache_budget() {
    spool_boundary("restore", &[1, 0]);
}

#[test]
fn bundle_budget_includes_the_entire_digest() {
    spool_boundary("export", &[1, 31, 32, 0]);
}
