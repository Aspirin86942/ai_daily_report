use super::{filter::has_allowed_extension, *};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

// 非时间边界测试以全部本地日期为窗口，跨午夜执行也能观测刚写入的文件。
fn local_request(root: &Path) -> DiscoveryRequest {
    DiscoveryRequest {
        work_dir: root.into(),
        start_date: NaiveDate::MIN,
        end_date: NaiveDate::MAX,
        window_start_utc: None,
        window_end_utc: None,
        follow_symlinks: false,
        allowed_extensions: vec![".md".into()],
        ignored_patterns: vec![],
        excluded_dirs: vec![],
    }
}

#[test]
fn timeout_inside_walk_stops_before_the_next_file_operation() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("report.md");
    fs::write(&file, "source").unwrap();
    let request = local_request(temp.path());
    let checks = AtomicUsize::new(0);
    let expired = AtomicBool::new(false);
    let result = discover_files_report(&request, DiscoveryMode::Strict, |path| {
        assert!(
            !expired.load(Relaxed),
            "a file operation was attempted after timeout"
        );
        if path == file && checks.fetch_add(1, Relaxed) == 1 {
            expired.store(true, Relaxed);
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(())
    });
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
    assert!(expired.load(Relaxed));
}

#[test]
fn discovery_only_keeps_partial_results_on_timeout_during_traversal() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("report.md");
    fs::write(&file, "temporary").unwrap();
    let mut request = local_request(temp.path());
    for fail_at in 0..3 {
        let checked = AtomicUsize::new(0);
        let error = discover_files_report(
            &request,
            DiscoveryMode::Partial {
                include_cloud: false,
            },
            |path| {
                assert_eq!(path, temp.path());
                if checked.fetch_add(1, Relaxed) == fail_at {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }
    let error = discover_files_report(
        &request,
        DiscoveryMode::Partial {
            include_cloud: false,
        },
        |path| {
            if path == file {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    request.work_dir = file.clone();
    let error = discover_files_with_diagnostics(&request).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert_eq!(
        error.to_string(),
        format!("work_dir is not a directory: {}", file.display())
    );
}

#[test]
fn cloud_observation_uses_only_the_enumerated_metadata_and_keeps_diagnostics() {
    let temp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap();
    let sample = temp.path().join("sample.md");
    fs::write(&sample, "source").unwrap();
    let metadata = fs::metadata(sample).unwrap();
    // 该路径没有实体文件。若尝试打开占位文件、解析整条路径或重新取时间，测试就会失败。
    let path = temp.path().join("missing-placeholder.md");
    let check = |_: &Path| Ok(());
    let observe = |mode, dates| {
        let observer = CandidateObserver {
            root: &root,
            window: DiscoveryWindow::Local(dates),
            check: &check,
            mode,
        };
        let mut report = DiscoveryReport::default();
        observer
            .observe_placeholder(&path, &metadata, &mut report)
            .unwrap();
        report
    };
    let excluded = NaiveDate::MIN..=NaiveDate::MIN;
    for mode in [
        DiscoveryMode::Strict,
        DiscoveryMode::Partial {
            include_cloud: false,
        },
    ] {
        let report = observe(mode, excluded.clone());
        assert!(report.files.is_empty());
        assert_eq!(report.issues.len(), 1);
        assert_eq!(report.issues[0].kind, DiscoveryIssueKind::CloudUnavailable);
        assert_eq!(
            report.issues[0].message,
            "cloud content unavailable locally; no hydration attempted"
        );
    }
    let cloud = DiscoveryMode::Partial {
        include_cloud: true,
    };
    assert_eq!(observe(cloud, excluded), DiscoveryReport::default());
    let admitted = observe(cloud, NaiveDate::MIN..=NaiveDate::MAX);
    assert!(admitted.issues.is_empty());
    assert_eq!(admitted.files.len(), 1);
    assert_eq!(admitted.files[0].path, contract_path_string(&path));
    assert_eq!(admitted.files[0].size_bytes, metadata.len());
    assert!(!path.exists());
}

#[test]
fn partial_walk_retains_verified_files_and_records_the_unvisited_scope() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("report.md");
    fs::write(&file, "test material").unwrap();
    let request = DiscoveryRequest {
        allowed_extensions: vec![".MD".into()],
        ..local_request(temp.path())
    };
    let seen_file = AtomicBool::new(false);
    let (result, root) = discover_files_report(
        &request,
        DiscoveryMode::Partial {
            include_cloud: false,
        },
        |path| {
            if path == temp.path() && seen_file.load(Relaxed) {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if path == file {
                seen_file.store(true, Relaxed);
            }
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(result.files.len(), 1);
    assert_eq!(root, fs::canonicalize(temp.path()).unwrap());
    assert!(result.files[0].still_at_discovered_path(&root));
    assert!(!result.files[0].still_at_discovered_path(Path::new("")));
    let other = tempfile::tempdir().unwrap();
    let outside = other.path().join("report.md");
    fs::write(&outside, "blocked").unwrap();
    assert!(resolved_candidate(&outside, &root).is_none());
    let mut reassigned = result.files[0].clone();
    let sibling = temp.path().join("other.md");
    fs::copy(&file, &sibling).unwrap();
    reassigned.path = contract_path_string(&sibling);
    assert!(!reassigned.still_at_discovered_path(&root));
    assert_eq!(result.issues.len(), 1);
    assert_eq!(result.issues[0].kind, DiscoveryIssueKind::Budget);
}

#[cfg(windows)]
#[test]
fn recheck_batches_keep_small_scans_on_the_caller_and_visit_every_path() {
    use std::sync::Mutex;
    let caller = std::thread::current().id();
    let check = |_: &Path| Ok(());
    for count in [3, walk::RecheckBatch::CAPACITY + 3] {
        let visited = Mutex::new(Vec::new());
        let recheck = |path: &Path, _: &mut DiscoveryReport| {
            visited
                .lock()
                .unwrap()
                .push((path.to_path_buf(), std::thread::current().id()));
            Ok(())
        };
        let mut batch = walk::RecheckBatch::default();
        let mut report = DiscoveryReport::default();
        let paths: Vec<_> = (0..count)
            .map(|i| PathBuf::from(format!("{i:04}.md")))
            .collect();
        for path in &paths {
            batch
                .push(path.clone(), &mut report, &check, &recheck)
                .unwrap();
        }
        batch.flush(&mut report, &check, &recheck).unwrap();
        let mut visited = visited.into_inner().unwrap();
        visited.sort_by(|left, right| left.0.cmp(&right.0));
        assert!(visited.iter().map(|entry| &entry.0).eq(&paths));
        let (full, tail) = visited.split_at(count.saturating_sub(3));
        assert!(tail.iter().all(|entry| entry.1 == caller));
        if count > 3 && std::thread::available_parallelism().unwrap().get() >= 2 {
            let threads: std::collections::HashSet<_> = full.iter().map(|entry| entry.1).collect();
            assert!(!threads.contains(&caller));
            assert!(threads.len() <= 4);
        }
    }
}

#[cfg(windows)]
#[test]
fn a_parallel_timeout_preserves_other_completed_observations() {
    if std::thread::available_parallelism().unwrap().get() < 2 {
        return;
    }
    let mut batch = walk::RecheckBatch::default();
    let mut report = DiscoveryReport::default();
    let check = |_: &Path| Ok(());
    let recheck = |path: &Path, report: &mut DiscoveryReport| {
        if path == Path::new("timed-out.md") {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if path == Path::new("verified.md") {
            report.issues.push(path_issue(
                DiscoveryIssueKind::Metadata,
                path,
                "observed".into(),
            ));
        }
        Ok(())
    };
    batch
        .push("timed-out.md".into(), &mut report, &check, &recheck)
        .unwrap();
    for _ in 2..walk::RecheckBatch::CAPACITY {
        batch
            .push("old.md".into(), &mut report, &check, &recheck)
            .unwrap();
    }
    let result = batch.push("verified.md".into(), &mut report, &check, &recheck);
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
    assert_eq!(report.issues.len(), 1);
    assert_eq!(report.issues[0].path.as_deref(), Some("verified.md"));
}

#[test]
fn allowed_extension_is_case_insensitive() {
    assert!(has_allowed_extension(
        &"REPORT.MD".to_lowercase(),
        &[".md".to_string()]
    ));
    assert!(!has_allowed_extension(
        &"REPORT.tmp".to_lowercase(),
        &[".md".to_string()]
    ));
}

#[test]
fn ignored_patterns_match_file_name_only() {
    let patterns = compile_patterns(&["~$*".to_string(), "*.tmp".to_string()]).unwrap();

    assert!(matches_ignored_pattern("~$draft.md", &patterns));
    assert!(matches_ignored_pattern("scratch.tmp", &patterns));
    assert!(!matches_ignored_pattern("report.md", &patterns));
}

#[test]
fn excluded_dir_matches_directory_and_children() {
    let root = PathBuf::from("/work/skip");

    assert!(is_excluded_dir(
        Path::new("/work/skip"),
        std::slice::from_ref(&root)
    ));
    assert!(is_excluded_dir(Path::new("/work/skip/nested"), &[root]));
    assert!(!is_excluded_dir(
        Path::new("/work/keep"),
        &[PathBuf::from("/work/skip")]
    ));
}

#[test]
fn discovery_request_defaults_missing_or_null_excluded_dirs() {
    let base = serde_json::json!({
        "work_dir": "/work",
        "start_date": "2026-05-25",
        "end_date": "2026-05-25",
        "allowed_extensions": [".md"],
        "ignored_patterns": []
    });

    let missing: DiscoveryRequest = serde_json::from_value(base.clone()).unwrap();
    let mut with_null = base;
    with_null["excluded_dirs"] = serde_json::Value::Null;
    let null_value: DiscoveryRequest = serde_json::from_value(with_null).unwrap();

    assert!(missing.excluded_dirs.is_empty());
    assert!(null_value.excluded_dirs.is_empty());
}

#[test]
fn discover_files_rejects_missing_work_dir() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    let request = local_request(&missing);

    let error = match discover_files_with_diagnostics(&request) {
        Ok(_) => panic!("missing work_dir must not be treated as an empty scan"),
        Err(error) => error,
    };

    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    assert!(
        error.to_string().contains("work_dir does not exist"),
        "unexpected error: {error}"
    );
}

#[test]
fn candidate_metadata_failure_is_a_structured_issue() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.md");
    let issue = read_candidate_metadata(&missing, &missing)
        .expect_err("missing candidate should return an issue");

    assert_eq!(issue.kind, DiscoveryIssueKind::Metadata);
    assert_eq!(issue.path, Some(contract_path_string(&missing)));
    assert!(issue.message.contains("cannot stat"));
}

#[test]
fn version_time_restores_nanoseconds_independently_of_display_precision() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("clock.md"), "x").unwrap();
    let mut observed = discover_files_with_diagnostics(&local_request(directory.path()))
        .unwrap()
        .files
        .pop()
        .unwrap();
    observed.modified_at = "1970-01-01T00:00:00.000000".into();
    observed.source_version = build_source_version(1_123_456_789, 1);
    assert_eq!(
        observed.modified_utc(),
        DateTime::from_timestamp(1, 123_456_789)
    );
    observed.source_version = build_source_version(0, 1);
    assert_eq!(observed.modified_utc(), Some(DateTime::UNIX_EPOCH));
    observed.source_version = build_source_version((u64::MAX as u128 + 1) * 1_000_000_000, 1);
    assert!(observed.modified_utc().is_none());
    observed.source_version = "mtime_ns=1:bad=1".into();
    assert!(observed.modified_utc().is_none());
}

#[test]
fn source_version_uses_mtime_ns_and_size() {
    assert_eq!(build_source_version(123, 456), "mtime_ns=123:size=456");
}

#[test]
fn date_range_includes_final_day_nanoseconds_and_excludes_next_day() {
    let start_date = NaiveDate::from_ymd_opt(2026, 5, 24).unwrap();
    let end_date = NaiveDate::from_ymd_opt(2026, 5, 25).unwrap();
    let final_day_last_ns = end_date.and_hms_nano_opt(23, 59, 59, 999_999_999).unwrap();
    let next_day_start = NaiveDate::from_ymd_opt(2026, 5, 26)
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap();

    let window = DiscoveryWindow::Local(start_date..=end_date);
    let utc = |time| Local.from_local_datetime(&time).unwrap().to_utc();
    assert!(window.contains(utc(final_day_last_ns)));
    assert!(!window.contains(utc(next_day_start)));
}

#[test]
fn date_range_accepts_the_maximum_valid_end_date() {
    let final_instant = NaiveDate::MAX
        .and_hms_nano_opt(23, 59, 59, 999_999_999)
        .unwrap();

    let request: DiscoveryRequest = serde_json::from_value(serde_json::json!({
        "work_dir": "/work", "allowed_extensions": [".md"], "ignored_patterns": [],
        "start_date": NaiveDate::MIN, "end_date": NaiveDate::MAX,
    }))
    .unwrap();
    let DiscoveryWindow::Local(days) = DiscoveryWindow::from_request(&request).unwrap() else {
        panic!("expected local calendar days");
    };
    assert!(days.contains(&final_instant.date()));
}

#[cfg(unix)]
#[test]
fn discover_files_includes_file_symlink_and_emits_stable_contract() {
    let fixture = tempfile::tempdir().unwrap();
    let work_dir = fixture.path().join("work");
    let target_dir = work_dir.join("targets");
    std::fs::create_dir(&work_dir).unwrap();
    std::fs::create_dir(&target_dir).unwrap();

    let target = target_dir.join("target.md");
    let regular = work_dir.join("regular.TXT");
    let link = work_dir.join("LINK.MD");
    std::fs::write(&target, "linked").unwrap();
    std::fs::write(&regular, "regular").unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let request = DiscoveryRequest {
        follow_symlinks: true,
        allowed_extensions: vec![".md".to_string(), ".txt".to_string()],
        ..local_request(&work_dir)
    };

    let files = discover_files_with_diagnostics(&request).unwrap().files;
    let paths: Vec<&str> = files.iter().map(|item| item.path.as_str()).collect();
    let mut sorted_paths = paths.clone();
    sorted_paths.sort();
    let target_path = target.canonicalize().unwrap().to_string_lossy().to_string();
    let link_path = link.to_string_lossy().to_string();

    assert_eq!(paths, sorted_paths);
    let linked_item = files
        .iter()
        .find(|item| item.path == link_path)
        .expect("file symlink should be discovered through target metadata");
    assert_eq!(linked_item.extension, ".md");
    assert_eq!(
        linked_item.file_identity,
        format!("bootstrap:{}", target_path.to_lowercase())
    );
    assert!(linked_item.source_version.starts_with("mtime_ns="));
    assert!(linked_item.source_version.contains(":size="));
    assert!(chrono::NaiveDateTime::parse_from_str(
        &linked_item.modified_at,
        "%Y-%m-%dT%H:%M:%S%.f"
    )
    .is_ok());
}

#[cfg(unix)]
#[test]
fn discover_files_keeps_symlink_path_when_target_suffix_differs() {
    let fixture = tempfile::tempdir().unwrap();
    let work_dir = fixture.path().join("work");
    let target_dir = work_dir.join("targets");
    std::fs::create_dir(&work_dir).unwrap();
    std::fs::create_dir(&target_dir).unwrap();

    let target = target_dir.join("target.txt");
    let link = work_dir.join("report.MD");
    std::fs::write(&target, "linked text").unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let request = DiscoveryRequest {
        follow_symlinks: true,
        ..local_request(&work_dir)
    };

    let files = discover_files_with_diagnostics(&request).unwrap().files;
    let target_metadata = std::fs::metadata(&target).unwrap();
    let target_path = target.canonicalize().unwrap().to_string_lossy().to_string();
    let expected_identity = format!("bootstrap:{}", target_path.to_lowercase());

    assert_eq!(files.len(), 1);
    let item = &files[0];
    assert_eq!(item.path, link.to_string_lossy());
    assert_eq!(item.extension, ".md");
    assert_eq!(item.file_identity, expected_identity);
    assert_eq!(item.size_bytes, target_metadata.len());
    assert_eq!(
        item.source_version,
        build_source_version(
            observed_file_time(&target_metadata).unwrap().1,
            target_metadata.len()
        )
    );
}
