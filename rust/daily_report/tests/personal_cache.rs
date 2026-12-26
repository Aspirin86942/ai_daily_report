#[cfg(any(windows, unix))]
#[path = "../../test_support/redirect.rs"]
pub mod redirect;

use ai_daily_report::{processing_cache::ProcessingSession, snapshots::SnapshotStore};
use chrono::Utc;
use std::{
    fs,
    sync::Arc,
    time::{Duration, Instant},
};

fn open(root: &std::path::Path) -> ProcessingSession {
    open_at(root, Utc::now())
}

fn open_at(root: &std::path::Path, now: chrono::DateTime<Utc>) -> ProcessingSession {
    ProcessingSession::at(
        root,
        now,
        Instant::now() + Duration::from_secs(30),
        32_768,
        8_192,
        Duration::ZERO,
    )
    .unwrap()
}

#[test]
fn reopening_an_unchanged_ledger_keeps_its_bytes_and_timestamp() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("cache");
    let ledger = root.join(".cache-ledger.json");
    let session = open(&root);
    session
        .quota
        .write(&root.join("existing"), b"held")
        .unwrap();
    drop(session);
    let stamp = std::time::UNIX_EPOCH + Duration::from_secs(1_789_001_234);
    let file = fs::File::options().write(true).open(&ledger).unwrap();
    file.set_modified(stamp).unwrap();
    drop(file);
    let before = fs::read(&ledger).unwrap();
    let session = open(&root);
    assert_eq!(session.quota.used_bytes().unwrap(), 8196);
    assert_eq!(fs::read(&ledger).unwrap(), before);
    assert_eq!(fs::metadata(&ledger).unwrap().modified().unwrap(), stamp);
    session.quota.write(&root.join("second"), b"ok").unwrap();
    assert_ne!(fs::read(&ledger).unwrap(), before);
}

#[test]
fn ledger_rejects_external_links_without_truncating_or_renaming_them() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("cache");
    let session = open(&root);
    let ledger = root.join(".cache-ledger.json");
    let next = root.join(".cache-ledger.next");
    let external = dir.path().join("external");
    let original = fs::read(&ledger).unwrap();
    fs::write(&external, b"preserve").unwrap();
    fs::hard_link(&external, &next).unwrap();
    let result = session.quota.write(&root.join("test"), b"abc");
    assert_eq!(fs::read(&external).unwrap(), b"preserve");
    assert!(result.is_err() && !root.join("test").exists());
    assert_eq!(fs::read(&next).unwrap(), b"preserve");
    assert_eq!(fs::read(&ledger).unwrap(), original);
    fs::remove_file(&next).unwrap();
    fs::hard_link(&ledger, &next).unwrap();
    assert!(session.quota.write(&root.join("test"), b"abc").is_err());
    assert_eq!(fs::read(&ledger).unwrap(), original);
}

#[test]
fn ledger_rejects_a_redirect_and_recovers_an_interrupted_regular_stage() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("cache");
    let session = open(&root);
    let next = root.join(".cache-ledger.next");
    let external = dir.path().join("external");
    fs::write(&external, b"preserve").unwrap();
    redirect::check_file_redirect(&external, &next, || {
        let error = session.quota.write(&root.join("item"), b"abc").unwrap_err();
        assert_eq!(error.code, "PROCESSING_PATH_REDIRECTED");
    });
    // 将重定向本身移回测试临时目录，兼容文件符号链接与目录联接。
    fs::rename(&next, dir.path().join("tested-redirect")).unwrap();
    session.quota.write(&root.join("item"), b"abc").unwrap();
    drop(session);
    fs::write(&next, b"{\"unfinished\":").unwrap();
    let recovered = open(&root);
    assert_eq!(recovered.quota.used_bytes().unwrap(), 8195);
    assert_eq!(fs::read(root.join("item")).unwrap(), b"abc");
    assert_eq!(fs::read(next).unwrap(), b"{\"unfinished\":");
}

#[test]
fn missing_material_cannot_grant_ownership_of_a_future_file() {
    let dir = tempfile::tempdir().unwrap();
    let session = open(dir.path());
    let path = session.quota.path("uninstalled").unwrap();
    let mut held = session.quota.reserve(32).unwrap();
    held.track(&path).unwrap();
    assert!(held.commit(std::slice::from_ref(&path)).is_err());
    fs::write(&path, b"foreign").unwrap();
    assert!(session.quota.remove(&path).is_err());
    assert_eq!(fs::read(path).unwrap(), b"foreign");
}

#[test]
fn missing_expired_file_releases_its_original_charge_once() {
    let dir = tempfile::tempdir().unwrap();
    let now = Utc::now();
    let session = open_at(dir.path(), now - chrono::Duration::days(8));
    let lost = session.snapshots_dir().join("lost.json");
    session.quota.write(&lost, b"payload").unwrap();
    drop(session);
    let session = open_at(dir.path(), now);
    let active = session.quota.reserve(64).unwrap();
    fs::remove_file(lost).unwrap();
    session.prune_snapshots().unwrap();
    session.prune_snapshots().unwrap();
    assert_eq!(session.quota.available_bytes().unwrap(), 24_576 - 64);
    drop(active);
    assert_eq!(session.quota.used_bytes().unwrap(), 8192);
}

#[cfg(windows)]
#[test]
fn mixed_case_snapshot_root_prunes_expired_entries_only() {
    let dir = tempfile::tempdir().unwrap();
    let now = Utc::now();
    fs::create_dir(dir.path().join("Snapshots")).unwrap();
    let session = open_at(dir.path(), now - chrono::Duration::days(8));
    let store =
        SnapshotStore::with_quota(session.snapshots_dir(), 24_576, session.quota.clone()).unwrap();
    let reference = store.put_bytes(&"d".repeat(32), "input", b"old").unwrap();
    let old = store.root.join(&reference.path);
    let keep = dir.path().join("Snapshots-extra/old");
    session.quota.write(&keep, b"other").unwrap();
    drop(store);
    drop(session);
    let session = open_at(dir.path(), now);
    session.prune_snapshots().unwrap();
    assert!(!old.exists());
    assert_eq!(fs::read(keep).unwrap(), b"other");
    assert!(session.snapshots_dir().is_dir());
    let store =
        SnapshotStore::with_quota(session.snapshots_dir(), 24_576, session.quota.clone()).unwrap();
    assert_eq!(
        store.put_bytes(&"d".repeat(32), "input", b"old").unwrap(),
        reference
    );
    session.prune_snapshots().unwrap();
    assert_eq!(fs::read(old).unwrap(), b"old");
}

#[test]
fn tracked_archive_charges_control_named_children_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("cache");
    let session = open(&root);
    let folder = session.quota.path("archive").unwrap();
    let mut held = session.quota.reserve(12).unwrap();
    held.track(&folder).unwrap();
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("index.sqlite3"), b"fake").unwrap();
    fs::write(folder.join("other"), b"retained").unwrap();
    held.commit(std::slice::from_ref(&folder)).unwrap();
    assert_eq!(session.quota.used_bytes().unwrap(), 8204);
    drop(session);
    let reopened = open(&root);
    assert_eq!(reopened.quota.used_bytes().unwrap(), 8204);
    let saved = dir.path().join("moved");
    fs::rename(&folder, &saved).unwrap();
    reopened.quota.remove(&folder).unwrap();
    assert_eq!(reopened.quota.used_bytes().unwrap(), 8192);
    assert_eq!(fs::read(saved.join("other")).unwrap(), b"retained");
}

#[test]
fn reference_digest_must_also_match_the_requested_filename() {
    let dir = tempfile::tempdir().unwrap();
    let store = SnapshotStore::new(dir.path().to_owned(), 8192).unwrap();
    let mut reference = store.put_bytes(&"a".repeat(32), "input", b"old").unwrap();
    fs::write(store.root.join(&reference.path), b"new").unwrap();
    reference.sha256 = ai_daily_report::snapshots::digest(b"new");
    assert_eq!(
        store.read_bytes(&reference).unwrap_err().code,
        "SNAPSHOT_HASH_MISMATCH"
    );
}

#[test]
fn scan_retention_removes_only_expired_snapshots_without_creating_archive() {
    let dir = tempfile::tempdir().unwrap();
    let now = Utc::now();
    let acquire = |at| {
        ProcessingSession::at(
            dir.path(),
            at,
            Instant::now() + Duration::from_secs(30),
            32_768,
            8_192,
            Duration::ZERO,
        )
        .unwrap()
    };
    let session = acquire(now - chrono::Duration::days(8));
    let expired = session.snapshots_dir().join("expired-run/expired.json");
    let historical = session.quota.root.join("history.txt");
    session.quota.write(&expired, b"old input").unwrap();
    session.quota.write(&historical, b"retained").unwrap();
    drop(session);
    let session = acquire(now);
    let fresh_dir = session.snapshots_dir().join("fresh-run");
    let fresh = fresh_dir.join("fresh.json");
    session.quota.write(&fresh, b"recoverable").unwrap();
    session.prune_snapshots().unwrap();
    assert!(!expired.exists());
    assert!(!expired.parent().unwrap().exists());
    assert!(session.snapshots_dir().is_dir());
    assert!(fresh_dir.is_dir());
    assert_eq!(fs::read(fresh).unwrap(), b"recoverable");
    assert_eq!(fs::read(historical).unwrap(), b"retained");
    assert!(!dir.path().join("archive").exists());
}

#[test]
fn pruning_never_follows_a_registered_filename_into_an_unregistered_directory() {
    for reopen in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::now();
        let start = |time| {
            ProcessingSession::at(
                &dir.path().join("cache"),
                time,
                Instant::now() + Duration::from_secs(30),
                32_768,
                8_192,
                Duration::ZERO,
            )
        };
        let session = start(now - chrono::Duration::days(8)).unwrap();
        let file = session.snapshots_dir().join("expired/registered.json");
        session.quota.write(&file, b"saved").unwrap();
        fs::rename(&file, dir.path().join("saved")).unwrap();
        fs::create_dir(&file).unwrap();
        let unrelated = file.join("not-a-snapshot.txt");
        fs::write(&unrelated, b"external").unwrap();
        if reopen {
            drop(session);
            if let Ok(session) = start(now) {
                assert!(session.prune_snapshots().is_err());
            }
        } else {
            assert!(session.quota.remove(&file).is_err());
        }
        assert_eq!(fs::read(dir.path().join("saved")).unwrap(), b"saved");
        assert_eq!(fs::read(unrelated).unwrap(), b"external");
    }
}

#[test]
fn pruning_respects_the_exact_retention_cutoff_and_a_changed_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let start = |now| {
        ProcessingSession::at(
            dir.path(),
            now,
            Instant::now() + Duration::from_secs(30),
            32_768,
            8_192,
            Duration::ZERO,
        )
        .unwrap()
    };
    let now = Utc::now();
    let session = start(now - chrono::Duration::days(7));
    let store =
        SnapshotStore::with_quota(session.snapshots_dir(), 24_576, Arc::clone(&session.quota))
            .unwrap();
    let saved = store
        .put_bytes(&"c".repeat(32), "model-request", b"original")
        .unwrap();
    let path = store.root.join(&saved.path);
    drop(store);
    drop(session);
    let session = start(now);
    session.prune_snapshots().unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"original");
    drop(session);
    fs::write(&path, b"external").unwrap();
    let session = start(now + chrono::Duration::microseconds(1));
    assert_eq!(
        session.prune_snapshots().unwrap_err().code,
        "SNAPSHOT_HASH_MISMATCH"
    );
    assert_eq!(fs::read(&path).unwrap(), b"external");
    assert_eq!(session.quota.expired().unwrap().len(), 1);
    fs::write(&path, b"original").unwrap();
    session.prune_snapshots().unwrap();
    assert!(!path.exists());
    assert_eq!(session.quota.used_bytes().unwrap(), 8192);
}

#[test]
fn pruning_preserves_new_and_pending_entries_across_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let now = Utc::now();
    let session = ProcessingSession::at(
        dir.path(),
        now - chrono::Duration::days(7) - chrono::Duration::microseconds(1),
        Instant::now() + Duration::from_secs(30),
        32_768,
        8_192,
        Duration::ZERO,
    )
    .unwrap();
    let root = session.snapshots_dir();
    for index in 0..8 {
        session
            .quota
            .write(&root.join(format!("run/{index}.json")), b"stale")
            .unwrap();
    }
    drop(session);
    let session = ProcessingSession::at(
        dir.path(),
        now,
        Instant::now() + Duration::from_secs(30),
        32_768,
        8_192,
        Duration::ZERO,
    )
    .unwrap();
    let fresh = root.join("run/fresh.json");
    session.quota.write(&fresh, b"ok").unwrap();
    let pending = root.join("run/pending.json");
    let mut reservation = session.quota.reserve(4).unwrap();
    reservation.track(&pending).unwrap();
    fs::write(&pending, b"work").unwrap();
    assert_eq!(
        session.quota.remove(&pending).unwrap_err().code,
        "PROCESSING_WRITE_CONFLICT"
    );
    session.prune_snapshots().unwrap();
    assert_eq!(session.quota.used_bytes().unwrap(), 8194);
    assert_eq!(fs::read(&pending).unwrap(), b"work");
    reservation.commit(std::slice::from_ref(&pending)).unwrap();
    drop(session);
    let reopened = open(dir.path());
    assert!(reopened.quota.expired().unwrap().is_empty());
    assert_eq!(reopened.quota.used_bytes().unwrap(), 8198);
    assert_eq!(fs::read(fresh).unwrap(), b"ok");
    assert_eq!(fs::read_dir(root.join("run")).unwrap().count(), 2);
}

#[test]
fn reservations_share_capacity_and_survive_reconciliation() {
    let dir = tempfile::tempdir().unwrap();
    let session = open(dir.path());
    let quota = &session.quota;
    let mut first = quota.reserve(16_000).unwrap();
    assert!(quota.reserve(10_000).is_err());
    let path = quota.root.join("material.txt");
    first.track(&path).unwrap();
    fs::write(&path, vec![b'a'; 12_000]).unwrap();
    first.commit(std::slice::from_ref(&path)).unwrap();
    assert_eq!(quota.used_bytes().unwrap(), 20_192);
    drop(session);
    let session = open(dir.path());
    assert_eq!(session.quota.used_bytes().unwrap(), 20_192);
    session.quota.remove(&path).unwrap();
    assert_eq!(session.quota.used_bytes().unwrap(), 8_192);
}

#[test]
fn unknown_files_and_redirects_fail_closed_without_deleting_data() {
    let dir = tempfile::tempdir().unwrap();
    let session = open(dir.path());
    assert!(session.quota.path("../escape").is_err());
    assert!(ProcessingSession::at(
        dir.path(),
        Utc::now(),
        Instant::now() + Duration::from_secs(1),
        32_768,
        8_192,
        Duration::ZERO
    )
    .is_err());
    fs::write(dir.path().join("unknown.txt"), b"preserve").unwrap();
    drop(session);
    assert!(ProcessingSession::at(
        dir.path(),
        Utc::now(),
        Instant::now() + Duration::from_secs(1),
        32_768,
        8_192,
        Duration::ZERO
    )
    .is_err());
    assert_eq!(
        fs::read(dir.path().join("unknown.txt")).unwrap(),
        b"preserve"
    );
}

#[test]
fn snapshots_reserve_both_paths_and_release_temporary_space() {
    let dir = tempfile::tempdir().unwrap();
    let session = open(dir.path());
    let store =
        SnapshotStore::with_quota(session.snapshots_dir(), 24_576, Arc::clone(&session.quota))
            .unwrap();
    let id = "a".repeat(32);
    let first = store
        .put_bytes(&id, "request", &vec![b'a'; 10_000])
        .unwrap();
    assert_eq!(store.read_bytes(&first).unwrap().len(), 10_000);
    assert!(store
        .put_bytes(&id, "response", &vec![b'b'; 10_000])
        .is_err());
    drop(store);
    drop(session);
    assert_eq!(open(dir.path()).quota.used_bytes().unwrap(), 18_192);
}

#[test]
fn immutable_reuse_at_zero_free_bytes_requires_intact_registered_content() {
    let dir = tempfile::tempdir().unwrap();
    let session = open(dir.path());
    let quota = &session.quota;
    let store =
        SnapshotStore::with_quota(session.snapshots_dir(), 24_576, Arc::clone(quota)).unwrap();
    let run = "a".repeat(32);
    let bytes = vec![b'x'; 12_288];
    let one = quota.reserve(1).unwrap();
    let write = || store.put_bytes(&run, "model-request", &bytes);
    assert_eq!(write().unwrap_err().code, "PROCESSING_CACHE_FULL");
    assert_eq!(store.total_bytes().unwrap(), 0);
    drop(one);
    let saved = write().unwrap();
    let _held = quota.reserve(12_288).unwrap();
    assert_eq!(write().unwrap(), saved);
    assert_eq!(quota.available_bytes().unwrap(), 0);
    let path = store.root.join(&saved.path);
    fs::write(&path, vec![b'y'; bytes.len()]).unwrap();
    assert_eq!(write().unwrap_err().code, "SNAPSHOT_HASH_MISMATCH");
    assert_eq!(fs::read(&path).unwrap(), vec![b'y'; bytes.len()]);
    fs::remove_file(&path).unwrap();
    assert_eq!(write().unwrap_err().code, "PROCESSING_WRITE_CONFLICT");
    assert!(!path.exists());
    assert_eq!(quota.available_bytes().unwrap(), 0);
}

#[test]
fn immutable_reuse_checks_quota_root_and_rejects_untracked_or_pending_files() {
    let dir = tempfile::tempdir().unwrap();
    let session = open(&dir.path().join("processing"));
    let quota = &session.quota;
    let run = "a".repeat(32);
    let bytes = b"existing";
    let external = SnapshotStore::new(dir.path().join("external"), 24_576).unwrap();
    let saved = external.put_bytes(&run, "model-plan", bytes).unwrap();
    let outside =
        SnapshotStore::with_quota(external.root.clone(), 24_576, Arc::clone(quota)).unwrap();
    assert_eq!(
        outside
            .put_bytes(&run, "model-plan", bytes)
            .unwrap_err()
            .code,
        "PROCESSING_PATH_INVALID"
    );
    assert_eq!(external.read_bytes(&saved).unwrap(), bytes);
    let store =
        SnapshotStore::with_quota(session.snapshots_dir(), 24_576, Arc::clone(quota)).unwrap();
    let path = store.root.join(&saved.path);
    fs::create_dir(path.parent().unwrap()).unwrap();
    let write = || store.put_bytes(&run, "model-plan", bytes);
    fs::write(&path, bytes).unwrap();
    assert_eq!(write().unwrap_err().code, "PROCESSING_UNKNOWN_FILE");
    assert_eq!(fs::read(&path).unwrap(), bytes);
    fs::remove_file(&path).unwrap();
    let mut other = quota.reserve(bytes.len() as u64).unwrap();
    other.track(&path).unwrap();
    fs::write(&path, bytes).unwrap();
    assert_eq!(write().unwrap_err().code, "PROCESSING_WRITE_CONFLICT");
    other.commit(&[path]).unwrap();
    assert_eq!(write().unwrap(), saved);
}

#[cfg(windows)]
#[test]
fn snapshots_round_trip_from_an_alternate_windows_processing_root() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("Processing Cache");
    fs::create_dir(&root).unwrap();
    let canonical = root.canonicalize().unwrap();
    let short = dir.path().join("PROCES~1");
    let alias = if short.is_dir() {
        short
    } else {
        // The Win32 device path also names this directory on volumes without 8.3 aliases.
        let path = canonical.to_str().unwrap().strip_prefix(r"\\?\").unwrap();
        std::path::PathBuf::from(format!(r"\\.\{path}"))
    };
    assert_eq!(alias.canonicalize().unwrap(), canonical);

    let session = open(&alias);
    let store =
        SnapshotStore::with_quota(session.snapshots_dir(), 24_576, Arc::clone(&session.quota))
            .unwrap();
    let bytes = br#"{"status":"ready"}"#;
    let snapshot = store.put_bytes(&"a".repeat(32), "request", bytes).unwrap();
    assert_eq!(store.read_bytes(&snapshot).unwrap(), bytes);
    let configured_path = alias
        .join(ai_daily_report::processing_cache::SNAPSHOTS_SUBDIR)
        .join(&snapshot.path);
    session.quota.remove(&configured_path).unwrap();
    assert!(!configured_path.exists());
}

#[test]
fn restart_releases_only_uninstalled_pending_paths() {
    let dir = tempfile::tempdir().unwrap();
    let session = open(dir.path());
    let run = "a".repeat(32);
    let bytes = b"request";
    let key = format!(
        "{run}/model-request-{}.json",
        ai_daily_report::snapshots::digest(bytes)
    );
    let missing = session.snapshots_dir().join(&key);
    let installed = session.snapshots_dir().join(&run).join("existing.json");
    fs::create_dir_all(installed.parent().unwrap()).unwrap();
    let mut interrupted = session.quota.reserve(100).unwrap();
    interrupted.track(&missing).unwrap();
    interrupted.track(&installed).unwrap();
    fs::write(&installed, b"saved").unwrap();
    std::mem::forget(interrupted);
    drop(session);

    let session = open(dir.path());
    assert_eq!(session.quota.used_bytes().unwrap(), 8192 + 5);
    let store =
        SnapshotStore::with_quota(session.snapshots_dir(), 24_576, Arc::clone(&session.quota))
            .unwrap();
    let reference = store.put_bytes(&run, "model-request", bytes).unwrap();
    assert_eq!(reference.path, key);
    assert_eq!(store.read_bytes(&reference).unwrap(), bytes);
    assert_eq!(fs::read(&installed).unwrap(), b"saved");
    assert_eq!(session.quota.used_bytes().unwrap(), 8192 + 5 + 7);
    fs::remove_file(&missing).unwrap();
    drop(store);
    drop(session);
    let session = open(dir.path());
    let store =
        SnapshotStore::with_quota(session.snapshots_dir(), 24_576, Arc::clone(&session.quota))
            .unwrap();
    assert_eq!(
        store
            .put_bytes(&run, "model-request", bytes)
            .unwrap_err()
            .code,
        "PROCESSING_WRITE_CONFLICT"
    );
}

#[test]
fn abandoned_writer_is_counted_and_over_limit_commit_cleans_only_its_paths() {
    let dir = tempfile::tempdir().unwrap();
    let session = open(dir.path());
    let mut reservation = session.quota.reserve(10).unwrap();
    let path = session.quota.root.join("interrupted.txt");
    reservation.track(&path).unwrap();
    fs::write(&path, b"partial").unwrap();
    std::mem::forget(reservation); // Emulate an exited writer with a durable pending entry.
    drop(session);
    // The forgotten Arc deliberately retains no OS lock; a new process reconciles actual bytes.
    let session = open(dir.path());
    assert_eq!(session.quota.used_bytes().unwrap(), 8199);
    let mut over = session.quota.reserve(4).unwrap();
    let rejected = session.quota.root.join("too-large.txt");
    over.track(&rejected).unwrap();
    fs::write(&rejected, b"12345").unwrap();
    assert!(over.commit(std::slice::from_ref(&rejected)).is_err());
    assert!(!rejected.exists());
    assert_eq!(fs::read(path).unwrap(), b"partial");
}

#[test]
fn legacy_directory_is_metered_recursively_but_removal_never_descends() {
    let dir = tempfile::tempdir().unwrap();
    let session = open(dir.path());
    let folder = session.quota.path("legacy").unwrap();
    let mut held = session.quota.reserve(12).unwrap();
    held.track(&folder).unwrap();
    fs::create_dir_all(folder.join("nested")).unwrap();
    let first = folder.join(".cache-ledger.json");
    let second = folder.join("nested/user.txt");
    fs::write(&first, b"data").unwrap();
    fs::write(&second, b"retained").unwrap();
    held.commit(std::slice::from_ref(&folder)).unwrap();
    assert_eq!(session.quota.used_bytes().unwrap(), 8192 + 12);
    drop(session);

    let reopened = open(dir.path());
    assert_eq!(reopened.quota.used_bytes().unwrap(), 8192 + 12);
    assert_eq!(
        reopened.quota.remove(&folder).unwrap_err().code,
        "PROCESSING_WRITE_CONFLICT"
    );
    assert_eq!(fs::read(first).unwrap(), b"data");
    assert_eq!(fs::read(second).unwrap(), b"retained");
}

#[test]
fn expired_deadline_and_invalid_ledger_leave_existing_files_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = dir.path().join(".cache-ledger.json");
    let path = dir.path().join("external.txt");
    fs::write(&path, b"external").unwrap();
    let acquire = |deadline| {
        ProcessingSession::at(
            dir.path(),
            Utc::now(),
            deadline,
            32_768,
            8_192,
            Duration::ZERO,
        )
    };
    for (raw, code) in [
        (vec![b' '; 2049], "PROCESSING_CACHE_FULL"),
        (b"{".to_vec(), "JSON_INVALID"),
    ] {
        fs::write(&ledger, &raw).unwrap();
        assert_eq!(
            acquire(Instant::now()).err().unwrap().code,
            "PROCESSING_DEADLINE"
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        assert_eq!(acquire(deadline).err().unwrap().code, code);
        assert_eq!(fs::read(&ledger).unwrap(), raw);
        assert_eq!(fs::read(&path).unwrap(), b"external");
    }
}

#[test]
fn partial_prune_persists_only_completed_removals_and_keeps_changed_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let now = Utc::now();
    let at = |time| {
        ProcessingSession::at(
            dir.path(),
            time,
            Instant::now() + Duration::from_secs(30),
            32_768,
            8_192,
            Duration::ZERO,
        )
        .unwrap()
    };
    let session = at(now - chrono::Duration::days(8));
    let store =
        SnapshotStore::with_quota(session.snapshots_dir(), 24_576, session.quota.clone()).unwrap();
    let first = store.put_bytes(&"a".repeat(32), "input", b"first").unwrap();
    let last = store.put_bytes(&"b".repeat(32), "input", b"last").unwrap();
    let first = store.root.join(first.path);
    let last = store.root.join(last.path);
    drop(store);
    drop(session);

    fs::write(&last, b"edited").unwrap();
    let session = at(now);
    assert_eq!(
        session.prune_snapshots().unwrap_err().code,
        "SNAPSHOT_HASH_MISMATCH"
    );
    assert!(!first.exists());
    assert_eq!(session.quota.used_bytes().unwrap(), 8192 + 6);
    drop(session);

    let reopened = at(now);
    let expired = reopened.quota.expired().unwrap();
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].canonicalize().unwrap(), last);
    assert_eq!(fs::read(&last).unwrap(), b"edited");
    assert_eq!(reopened.quota.used_bytes().unwrap(), 8192 + 6);
}

#[test]
fn failed_extra_registration_keeps_the_first_file_and_can_retry_the_same_key() {
    let dir = tempfile::tempdir().unwrap();
    let session = open(dir.path());
    let quota = &session.quota;
    let keep = quota.root.join("保留.txt");
    let temporary = quota.root.join("临时.txt");
    let ledger = quota.root.join(".cache-ledger.json");
    let blocked = quota.root.join(".cache-ledger.next");
    let mut writer = quota.reserve(12).unwrap();
    writer.track(&keep).unwrap();
    fs::write(&keep, b"keep").unwrap();
    let before = fs::read(&ledger).unwrap();
    fs::create_dir(&blocked).unwrap();
    assert_eq!(writer.track(&temporary).unwrap_err().code, "IO_FAILED");
    assert_eq!(fs::read(&ledger).unwrap(), before);
    assert_eq!(quota.available_bytes().unwrap(), 24_576 - 12);
    fs::remove_dir(&blocked).unwrap();
    writer.track(&temporary).unwrap();
    fs::write(&temporary, b"temp").unwrap();
    writer.commit(std::slice::from_ref(&keep)).unwrap();
    assert!(!temporary.exists());
    assert_eq!(fs::read(&keep).unwrap(), b"keep");
    assert_eq!(quota.available_bytes().unwrap(), 24_576 - 4);
    drop(session);
    assert_eq!(open(dir.path()).quota.used_bytes().unwrap(), 8192 + 4);
}

#[test]
fn snapshot_reuse_preserves_frozen_json_tokens_and_rejects_invalid_names() {
    let dir = tempfile::tempdir().unwrap();
    let session = open(dir.path());
    let store =
        SnapshotStore::with_quota(session.snapshots_dir(), 24_576, session.quota.clone()).unwrap();
    let run = "a".repeat(32);
    for (id, kind) in [
        ("../escape", "input"),
        (&run[..31], "input"),
        (&run, "a/b"),
        (&run, ".."),
    ] {
        assert_eq!(
            store.put_bytes(id, kind, b"data").unwrap_err().code,
            "SNAPSHOT_PATH_INVALID"
        );
    }
    assert_eq!(session.quota.used_bytes().unwrap(), 8192);
    let mut used = 8192;
    for (kind, version) in [
        ("personal-input", 5),
        ("personal-materials", 7),
        ("model-plan", 8),
    ] {
        let raw =
            format!(" {{\"version\":{version},\"n\":18446744073709551616001,\"d\":1E4096}} \r\n");
        let snapshot = store.put_bytes(&run, kind, raw.as_bytes()).unwrap();
        let value = store.read(&snapshot).unwrap();
        assert_eq!(
            ai_daily_report::snapshots::canonical_json(&value).unwrap(),
            format!("{{\"d\":1e+4096,\"n\":18446744073709551616001,\"version\":{version}}}")
                .as_bytes()
        );
        assert_eq!(store.read_bytes(&snapshot).unwrap(), raw.as_bytes());
        assert_eq!(
            store.put_bytes(&run, kind, raw.as_bytes()).unwrap(),
            snapshot
        );
        used += raw.len() as u64;
        assert_eq!(session.quota.used_bytes().unwrap(), used);
    }
    let ordinary = store
        .put_bytes(&run, "model-request", br#"{"version":8,"d":1E4096}"#)
        .unwrap();
    assert_eq!(
        store.read(&ordinary).unwrap_err().code,
        "SNAPSHOT_JSON_INVALID"
    );
}
