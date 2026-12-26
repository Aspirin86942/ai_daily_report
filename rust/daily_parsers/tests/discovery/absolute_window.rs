use super::redirect;
use chrono::{DateTime, NaiveDate, Utc};
use daily_parsers::discovery::{
    archived_path_allowed, discover_files_until, discover_files_with_diagnostics,
    ArchivedPathFilter, DiscoveryIssueKind, DiscoveryRequest,
};
use std::{fs, time::SystemTime};

fn request(root: &std::path::Path) -> DiscoveryRequest {
    DiscoveryRequest {
        work_dir: root.to_path_buf(),
        // Deliberately outside the UTC window: tests prove that absolute bounds
        // control discovery independently of the system's local calendar.
        start_date: NaiveDate::from_ymd_opt(2000, 1, 1).unwrap(),
        end_date: NaiveDate::from_ymd_opt(2000, 1, 1).unwrap(),
        window_start_utc: Some("2026-10-10T16:00:00Z".parse().unwrap()),
        window_end_utc: Some("2026-10-11T16:00:00Z".parse().unwrap()),
        follow_symlinks: false,
        allowed_extensions: vec![".md".to_string()],
        ignored_patterns: vec!["~$*".to_string()],
        excluded_dirs: vec![".git".into()],
    }
}

#[cfg(any(windows, unix))]
#[test]
fn discovered_root_is_not_reassigned_when_a_parent_link_changes() {
    use daily_parsers::discovery::discover_with_root_until;
    let dir = tempfile::tempdir().unwrap();
    let logical = dir.path().join("work");
    let other = dir.path().join("elsewhere");
    for folder in [&logical, &other] {
        write_at(folder, "entry.md", "2026-10-11T02:00:00Z");
    }
    let stop = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let (report, resolved) = discover_with_root_until(&request(&logical), stop).unwrap();
    assert_eq!(report.files.len(), 1);
    let file = &report.files[0];
    assert!(file.still_at_discovered_path(&resolved));
    fs::rename(&logical, dir.path().join("prior")).unwrap();
    assert!(!file.still_at_discovered_path(&resolved));
    redirect::symlink_directory(&other, &logical);
    assert!(!file.still_at_discovered_path(&resolved));
}

#[cfg(any(windows, unix))]
#[test]
fn same_size_and_time_under_an_excluded_directory_cannot_replace_an_admission() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for name in ["source/entry.md", ".git/entry.md"] {
        write_at(root, name, "2026-10-11T02:00:00Z");
    }
    let report = discover_files_with_diagnostics(&request(root)).unwrap();
    assert_eq!(report.files.len(), 1);
    let actual = root.canonicalize().unwrap();
    let source = root.join("source");
    fs::rename(&source, root.join("prior")).unwrap();
    redirect::symlink_directory(&root.join(".git"), &source);
    let file = &report.files[0];
    assert!(std::path::Path::new(&file.path)
        .canonicalize()
        .unwrap()
        .starts_with(&actual));
    assert!(!file.still_at_discovered_path(&actual));
}

fn write_at(root: &std::path::Path, name: &str, timestamp: &str) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let file = fs::File::create(&path).unwrap();
    let instant: DateTime<Utc> = timestamp.parse().unwrap();
    file.set_times(fs::FileTimes::new().set_modified(SystemTime::from(instant)))
        .unwrap();
}

#[test]
fn excluded_directory_link_does_not_report_a_coverage_gap() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    write_at(outside.path(), "ignored.md", "2026-10-11T01:00:00Z");
    let link = root.path().join("node_modules");
    redirect::symlink_directory(outside.path(), &link);
    let mut input = request(root.path());
    input.excluded_dirs.push("node_modules".into());
    let result = discover_files_with_diagnostics(&input).unwrap();
    assert!(result.files.is_empty());
    assert!(result.issues.is_empty());
}

#[test]
fn local_window_includes_both_calendar_days_and_excludes_their_neighbors() {
    use chrono::{Local, TimeZone};
    let dir = tempfile::tempdir().unwrap();
    let mut input = request(dir.path());
    input.window_start_utc = None;
    input.window_end_utc = None;
    input.start_date = NaiveDate::from_ymd_opt(2026, 5, 24).unwrap();
    input.end_date = NaiveDate::from_ymd_opt(2026, 5, 25).unwrap();
    for (day, hour) in [(23, 23), (24, 0), (25, 23), (26, 0)] {
        let local = Local.with_ymd_and_hms(2026, 5, day, hour, 30, 0).unwrap();
        write_at(dir.path(), &format!("{day}.md"), &local.to_rfc3339());
    }
    let report = discover_files_with_diagnostics(&input).unwrap();
    assert!(report.issues.is_empty());
    assert_eq!(report.files.len(), 2);
    assert!(report.files[0].path.ends_with("24.md"));
    assert!(report.files[1].path.ends_with("25.md"));
}

#[test]
fn local_window_reports_invalid_file_time_instead_of_silently_excluding_it() {
    let dir = tempfile::tempdir().unwrap();
    write_at(dir.path(), "early.md", "1969-12-30T12:00:00Z");
    let mut input = request(dir.path());
    let absolute = discover_files_with_diagnostics(&input).unwrap();
    assert!(absolute.files.is_empty() && absolute.issues.is_empty());
    input.window_start_utc = None;
    input.window_end_utc = None;
    let local = discover_files_with_diagnostics(&input).unwrap();
    assert!(local.files.is_empty());
    assert_eq!(local.issues.len(), 1);
    assert_eq!(local.issues[0].kind, DiscoveryIssueKind::ModifiedTime);
    assert!(local.issues[0].message.contains("before unix epoch"));
}

#[test]
fn invalid_window_precedes_deadline_and_valid_utc_bounds_override_reversed_dates() {
    let dir = tempfile::tempdir().unwrap();
    let mut input = request(&dir.path().join("missing"));
    input.start_date = NaiveDate::MAX;
    input.end_date = NaiveDate::MIN;
    let expired = std::time::Instant::now();
    let failure =
        |input: &DiscoveryRequest| discover_files_until(input, expired).unwrap_err().kind();
    assert_eq!(failure(&input), std::io::ErrorKind::TimedOut);
    let start = input.window_start_utc;
    let end = input.window_end_utc;
    for (a, b) in [
        (None, None),
        (start, None),
        (None, end),
        (end, start),
        (start, start),
    ] {
        input.window_start_utc = a;
        input.window_end_utc = b;
        assert_eq!(failure(&input), std::io::ErrorKind::InvalidInput);
    }
}

#[test]
fn utc_start_is_inclusive_end_is_exclusive_even_when_local_dates_differ() {
    let dir = tempfile::tempdir().unwrap();
    write_at(dir.path(), "before.md", "2026-10-10T15:59:59.999999Z");
    write_at(dir.path(), "start.md", "2026-10-10T16:00:00Z");
    write_at(dir.path(), "last.md", "2026-10-11T15:59:59.999999Z");
    write_at(dir.path(), "end.md", "2026-10-11T16:00:00Z");
    let report = discover_files_with_diagnostics(&request(dir.path())).unwrap();
    assert!(report.issues.is_empty());
    let names: Vec<_> = report
        .files
        .iter()
        .map(|f| {
            std::path::Path::new(&f.path)
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
        })
        .collect();
    assert_eq!(names, ["last.md", "start.md"]);
}

#[cfg(windows)]
#[test]
fn an_update_through_another_hard_link_is_in_the_current_window() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    fs::create_dir(&work).unwrap();
    write_at(dir.path(), "writer.md", "2026-10-09T01:00:00Z");
    let link = work.join("report.md");
    fs::hard_link(dir.path().join("writer.md"), &link).unwrap();
    let input = request(&work);
    assert!(discover_files_with_diagnostics(&input)
        .unwrap()
        .files
        .is_empty());
    // NTFS may keep the old timestamp in the other name's directory entry.
    write_at(dir.path(), "writer.md", "2026-10-11T01:00:00Z");
    let enumerated = fs::read_dir(&work)
        .unwrap()
        .map(Result::unwrap)
        .find(|item| item.path() == link)
        .unwrap()
        .metadata()
        .unwrap()
        .modified()
        .unwrap();
    let report = discover_files_until(
        &input,
        std::time::Instant::now() + std::time::Duration::from_secs(5),
    )
    .unwrap();
    let mtime = fs::File::open(&link)
        .unwrap()
        .metadata()
        .unwrap()
        .modified()
        .unwrap();
    println!(
        "NTFS directory timestamp stale after alias write: {}",
        mtime != enumerated
    );
    assert!(report.issues.is_empty());
    assert_eq!(report.files.len(), 1);
    assert!(std::path::Path::new(&report.files[0].path).ends_with("report.md"));
    let ns = mtime
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    assert_eq!(
        report.files[0].source_version,
        format!("mtime_ns={ns}:size=0")
    );
    write_at(dir.path(), "writer.md", "2026-10-11T16:00:00Z");
    let report = discover_files_with_diagnostics(&input).unwrap();
    assert!(report.issues.is_empty());
    assert!(report.files.is_empty());
}

#[cfg(windows)]
#[test]
fn a_large_discovery_batch_preserves_hard_links_and_exclusions_in_path_order() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    let old = "2026-10-09T01:00:00Z";
    let current = "2026-10-11T01:00:00Z";
    for index in 0..520 {
        write_at(
            &work,
            &format!("project{}/old{index:03}.md", index / 130),
            old,
        );
    }
    let expected = ["project0/current.md", "project3/current.md"];
    for (index, path) in expected.iter().enumerate() {
        let writer = format!("writer{index}.md");
        write_at(dir.path(), &writer, old);
        fs::hard_link(dir.path().join(&writer), work.join(path)).unwrap();
        write_at(dir.path(), &writer, current);
    }
    write_at(&work, "project0/.git/ignored.md", current);
    write_at(&work, "project3/private/ignored.md", current);
    write_at(&work, "project3/~$ignored.md", current);
    let mut input = request(&work);
    input.excluded_dirs.push("project3/private".into());
    let report = discover_files_until(
        &input,
        std::time::Instant::now() + std::time::Duration::from_secs(10),
    )
    .unwrap();
    let paths: Vec<_> = report
        .files
        .iter()
        .map(|item| {
            std::path::Path::new(&item.path)
                .strip_prefix(&work)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    assert_eq!(paths, expected);
    assert!(report.issues.is_empty());
}

#[test]
fn ignored_directories_are_excluded_at_every_depth() {
    let dir = tempfile::tempdir().unwrap();
    write_at(dir.path(), "project/.git/cache.md", "2026-10-11T10:00:00Z");
    write_at(dir.path(), "project/report.md", "2026-10-11T10:00:00Z");
    write_at(dir.path(), "project/~$temp.md", "2026-10-11T10:00:00Z");
    let report = discover_files_with_diagnostics(&request(dir.path())).unwrap();
    assert!(report.issues.is_empty());
    assert_eq!(report.files.len(), 1);
    assert!(report.files[0].path.ends_with("report.md"));
}

#[test]
fn nested_exclusions_respect_component_boundaries_and_archived_patterns() {
    let dir = tempfile::tempdir().unwrap();
    let mut input = request(dir.path());
    input.excluded_dirs.push("reports/private".into());
    for name in [
        "reports/private/a.md",
        "reports/private_backup/b.md",
        "reports/public/.GiT/c.md",
        "other/private/d.md",
        "reports/public/e.md",
    ] {
        write_at(dir.path(), name, "2026-10-11T10:00:00Z");
    }
    let report = discover_files_with_diagnostics(&input).unwrap();
    assert!(report.issues.is_empty());
    let names: Vec<_> = report
        .files
        .iter()
        .map(|file| {
            std::path::Path::new(&file.path)
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
        })
        .collect();
    assert_eq!(names, ["d.md", "b.md", "e.md"]);
    let allowed = |name: &str, patterns: &[String]| {
        archived_path_allowed(
            &dir.path().join(name),
            dir.path(),
            &input.allowed_extensions,
            patterns,
            &input.excluded_dirs,
        )
    };
    assert!(!allowed("reports/private/a.md", &[]).unwrap());
    assert!(!allowed("reports/private/missing.md", &[]).unwrap());
    assert!(!allowed("reports/private/gone/missing.md", &[]).unwrap());
    assert!(allowed("reports/private_backup/b.md", &[]).unwrap());
    assert!(allowed("reports/private_backup/missing.md", &[]).unwrap());
    assert!(!allowed("reports/public/.GiT/c.md", &[]).unwrap());
    assert!(allowed("other/private/d.md", &[]).unwrap());
    assert!(allowed("other/offline/missing.md", &[]).unwrap());
    assert!(!allowed("reports/public/e.md", &["Pub*".into()]).unwrap());
    assert_eq!(
        allowed("reports/.git/denied.exe", &["[".into()])
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::InvalidInput
    );
}

#[test]
#[cfg(windows)]
fn missing_nested_exclusions_match_only_the_configured_windows_path() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let excluded = [
        r"reports\Private/ledger".into(),
        root.canonicalize().unwrap().join(r"Old\Secrets"),
    ];
    let allowed = |name: &str| {
        archived_path_allowed(&root.join(name), root, &[".md".into()], &[], &excluded).unwrap()
    };
    fs::create_dir_all(root.join("reports/private/ledger")).unwrap();
    assert!(!allowed(r"REPORTS/private\Ledger/gone.md"));
    fs::rename(root.join("reports"), root.join("moved")).unwrap();
    assert!(!allowed(r"REPORTS/private\Ledger/sub/gone.md"));
    assert!(!allowed(r"old\SECRETS/gone.md"));
    for name in [
        "reports/private/ledger_backup/a.md",
        "moved/private/ledger/a.md",
        "other/reports/private/ledger/a.md",
        "reports/other/ledger/a.md",
        "old/secrets2/a.md",
    ] {
        assert!(allowed(name), "{name}");
    }
}

#[test]
fn missing_exclusions_match_both_spellings_of_an_aliased_root() {
    let temp = tempfile::tempdir().unwrap();
    let real = temp.path().join("real");
    let alias = temp.path().join("alias");
    fs::create_dir(&real).unwrap();
    redirect::symlink_directory(&real, &alias);
    for (root, other) in [(&alias, &real), (&real, &alias)] {
        let rules =
            ArchivedPathFilter::new(&[".md".into()], &[], &[other.join("old/secrets")]).unwrap();
        assert!(!rules
            .allows(&root.join("old/secrets/lost/a.md"), root)
            .unwrap());
        assert!(rules.allows(&root.join("old/secrets2/a.md"), root).unwrap());
        fs::create_dir_all(real.join("old/secrets")).unwrap();
        assert!(!rules.allows(&root.join("old/secrets/a.md"), root).unwrap());
        fs::remove_dir(real.join("old/secrets")).unwrap();
    }
}

#[test]
fn excluded_names_match_unicode_case_in_discovery_and_archive() {
    let dir = tempfile::tempdir().unwrap();
    let mut input = request(dir.path());
    input.excluded_dirs.push("ÉQUIPE".into());
    for name in ["branch/équipe/a.md", "branch/équipe-2/b.md"] {
        write_at(dir.path(), name, "2026-10-11T10:00:00Z");
    }
    let report = discover_files_with_diagnostics(&input).unwrap();
    assert!(report.issues.is_empty());
    assert_eq!(report.files.len(), 1);
    assert!(report.files[0].path.ends_with("b.md"));
    for (name, allowed) in [
        ("branch/équipe/a.md", false),
        ("branch/éQuiPe/missing.md", false),
        ("branch/équipe-2/b.md", true),
    ] {
        assert_eq!(
            archived_path_allowed(
                &dir.path().join(name),
                dir.path(),
                &input.allowed_extensions,
                &input.ignored_patterns,
                &input.excluded_dirs,
            )
            .unwrap(),
            allowed,
            "{name}"
        );
    }
}

#[test]
fn archived_directory_names_only_apply_to_parent_directories_below_the_root() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("archive/ÉQUIPE/project");
    let mut input = request(&root);
    input.excluded_dirs = vec![
        "archive/".into(),
        "équipe".into(),
        "notes.md/".into(),
        "drafts".into(),
    ];
    let filter = ArchivedPathFilter::new(
        &input.allowed_extensions,
        &input.ignored_patterns,
        &input.excluded_dirs,
    )
    .unwrap();
    let names = [
        ("a/notes.md", true),
        ("a/archive/ok.md", true),
        ("b.md", true),
        ("drafts/hidden.md", false),
        ("a/équipe/hidden.md", false),
        ("a/drafts/hidden.md", false),
        ("archive/hidden.md", false),
        ("notes.md/hidden.md", false),
    ];
    for (name, _) in names {
        write_at(&root, name, "2026-10-11T10:00:00Z");
    }
    let report = discover_files_with_diagnostics(&input).unwrap();
    assert!(report.issues.is_empty());
    for (name, allowed) in names {
        let path = root.join(name);
        assert_eq!(
            report
                .files
                .iter()
                .any(|file| std::path::Path::new(&file.path) == path),
            allowed,
            "discovery {name}"
        );
        assert_eq!(
            filter.allows(&path, &root).unwrap(),
            allowed,
            "frozen {name}"
        );
    }
}

#[test]
fn excluded_parent_components_survive_moving_the_original_directory() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut input = request(root);
    input.excluded_dirs.push("reports/old/../private".into());
    fs::create_dir_all(root.join("reports/old")).unwrap();
    write_at(root, "reports/private/a.md", "2026-10-11T10:00:00Z");
    assert!(discover_files_with_diagnostics(&input)
        .unwrap()
        .files
        .is_empty());
    let filter =
        ArchivedPathFilter::new(&input.allowed_extensions, &[], &input.excluded_dirs).unwrap();
    drop(input);
    let allowed = |name: &str| filter.allows(&root.join(name), root).unwrap();
    assert!(!allowed("reports/private/a.md"));
    fs::rename(root.join("reports/private"), root.join("reports/moved")).unwrap();
    assert!(!allowed("reports/private/a.md"));
    assert!(!allowed("reports/other/../private/deeper/a.md"));
    assert!(allowed("reports/moved/a.md"));
    assert!(allowed("reports/private_backup/a.md"));
    assert!(allowed("elsewhere/reports/private/a.md"));
}

#[test]
fn archived_filter_keeps_extension_and_pattern_checks_for_virtual_names() {
    let extensions = vec![".docx".into(), ".xls".into()];
    let patterns = vec!["blocked.docx".into(), "财务[12].xls".into(), "*.tmp".into()];
    let filter = ArchivedPathFilter::new(&extensions, &patterns, &[]).unwrap();
    let root = std::path::Path::new(".");
    for (name, expected) in [
        ("blocked.xls", true),
        ("BLOCKED.docx", false),
        ("财务1.XLS", false),
        ("财务3.xls", true),
        ("other.tmp/notes.docx", false),
        ("notes.pdf", false),
    ] {
        let path = std::path::Path::new(name);
        assert_eq!(filter.allows(path, root).unwrap(), expected, "{name}");
        assert_eq!(
            archived_path_allowed(path, root, &extensions, &patterns, &[]).unwrap(),
            expected
        );
    }
    assert!(ArchivedPathFilter::new(&extensions, &["[".into()], &[]).is_err());
}

#[test]
fn archived_filter_owns_rules_and_resolves_exclusions_on_each_call() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let filter = ArchivedPathFilter::new(
        &[".md".into()],
        &["skip*.md".into()],
        &["ÉQUIPE".into(), "policy/current".into()],
    )
    .unwrap();
    let path = root.join("reports/a.md");
    write_at(root, "reports/a.md", "2026-10-11T10:00:00Z");
    let historical = root.join("reports/removed/a.md");
    assert!(filter.allows(&historical, root).unwrap());
    assert!(filter.allows(&path, root).unwrap());
    for name in [
        "reports/a.xls",
        "reports/Skip1.md",
        "reports/équipe/a.md",
        "policy/current/a.md",
    ] {
        assert!(!filter.allows(&root.join(name), root).unwrap(), "{name}");
    }
    assert!(filter
        .allows(&root.join("policy/current/a.md"), &root.join("other"))
        .unwrap());
    fs::create_dir(root.join("policy")).unwrap();
    redirect::symlink_directory(&root.join("reports"), &root.join("policy/current"));
    assert!(!filter.allows(&path, root).unwrap());
    assert!(!filter.allows(&historical, root).unwrap());
    fs::rename(root.join("policy/current"), root.join("policy/previous")).unwrap();
    assert!(filter.allows(&path, root).unwrap());
    assert!(filter.allows(&historical, root).unwrap());
    fs::create_dir(root.join("policy/current")).unwrap();
    assert!(filter.allows(&path, root).unwrap());
    assert!(filter.allows(&historical, root).unwrap());
}

#[test]
fn incomplete_window_is_rejected_before_traversal() {
    let dir = tempfile::tempdir().unwrap();
    let mut input = request(dir.path());
    input.window_end_utc = None;
    assert_eq!(
        discover_files_with_diagnostics(&input).unwrap_err().kind(),
        std::io::ErrorKind::InvalidInput
    );
}

#[test]
fn expired_active_walk_does_not_even_stat_a_missing_root() {
    let temp = tempfile::tempdir().unwrap();
    let input = request(&temp.path().join("missing"));
    let deadline = std::time::Instant::now();
    assert_eq!(
        discover_files_until(&input, deadline).unwrap_err().kind(),
        std::io::ErrorKind::TimedOut
    );
    assert_eq!(
        discover_files_with_diagnostics(&input).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
}

#[test]
fn directory_redirection_is_checked_even_when_link_creation_needs_a_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    write_at(outside.path(), "real/外部/other.md", "2026-10-11T10:00:00Z");
    fs::create_dir(dir.path().join("nested")).unwrap();
    let link = dir.path().join("nested/outside");
    redirect::link_directory(&outside.path().join("real/外部"), &link);
    let mut input = request(dir.path());
    for (follow, kind) in [
        (false, DiscoveryIssueKind::LinkExcluded),
        (true, DiscoveryIssueKind::OutsideRoot),
    ] {
        input.follow_symlinks = follow;
        let report = discover_files_with_diagnostics(&input).unwrap();
        assert!(report.files.is_empty());
        assert_eq!(report.issues.len(), 1);
        assert_eq!(report.issues[0].kind, kind);
        if follow {
            assert_eq!(report.issues[0].message, "link target is outside work_dir");
        }
    }
}

#[test]
fn followed_directory_aliases_keep_the_first_path_and_diagnose_cycles() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    write_at(base, "real/note.md", "2026-10-11T10:00:00Z");
    redirect::link_directory(&base.join("real"), &base.join("alias"));
    redirect::link_directory(base, &base.join("back"));
    let mut input = request(base);
    input.follow_symlinks = true;
    let stop = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let report = discover_files_until(&input, stop).unwrap();
    assert_eq!(report.files.len(), 1);
    assert_eq!(
        std::path::Path::new(&report.files[0].path),
        base.join("alias/note.md")
    );
    assert!(report.files[0].still_at_discovered_path(&base.canonicalize().unwrap()));
    assert_eq!(report.issues.len(), 2);
    assert_eq!(report.issues[0].kind, DiscoveryIssueKind::Walk);
    assert_eq!(report.issues[0].message, "directory link cycle");
    assert_eq!(report.issues[1].kind, DiscoveryIssueKind::Alias);
    assert_eq!(
        std::path::Path::new(report.issues[1].path.as_deref().unwrap()),
        base.join("real/note.md")
    );
}

#[test]
fn unresolved_link_keeps_the_outside_root_diagnostic() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let target = root.join("real");
    fs::create_dir(&target).unwrap();
    redirect::link_directory(&target, &root.join("alias"));
    fs::rename(target, root.join("moved")).unwrap();
    let mut input = request(root);
    input.follow_symlinks = true;
    let report = discover_files_with_diagnostics(&input).unwrap();
    assert!(report.files.is_empty());
    assert_eq!(report.issues.len(), 1);
    assert_eq!(report.issues[0].kind, DiscoveryIssueKind::OutsideRoot);
    assert_eq!(report.issues[0].message, "link target is outside work_dir");
}

#[test]
fn links_are_diagnosed_and_cannot_escape_the_root() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    write_at(outside.path(), "outside.md", "2026-10-11T10:00:00Z");
    let target = outside.path().join("outside.md");
    let link = dir.path().join("link.md");
    redirect::check_file_redirect(&target, &link, || {
        let mut input = request(dir.path());
        let report = discover_files_with_diagnostics(&input).unwrap();
        assert!(report.files.is_empty());
        assert_eq!(report.issues[0].kind, DiscoveryIssueKind::LinkExcluded);
        input.follow_symlinks = true;
        let report = discover_files_with_diagnostics(&input).unwrap();
        assert!(report.files.is_empty());
        assert_eq!(report.issues[0].kind, DiscoveryIssueKind::OutsideRoot);
    });
}

#[cfg(windows)]
#[test]
#[ignore = "release timing on a synthetic Windows directory tree"]
fn synthetic_directory_discovery() {
    let dir = tempfile::tempdir().unwrap();
    for project in 0..16 {
        for item in 0..128 {
            write_at(
                dir.path(),
                &format!("project{project:02}/old{item:03}.md"),
                "2026-10-09T01:00:00Z",
            );
        }
        write_at(
            dir.path(),
            &format!("project{project:02}/today.md"),
            "2026-10-11T10:00:00Z",
        );
    }
    let request = request(dir.path());
    let mut samples = Vec::new();
    for _ in 0..12 {
        let started = std::time::Instant::now();
        let result = discover_files_with_diagnostics(&request).unwrap();
        samples.push(started.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(result.files.len(), 16);
        assert!(result.files.iter().all(|f| f.path.ends_with("today.md")));
        assert!(result.issues.is_empty());
    }
    println!("synthetic discovery ms: {samples:.2?}");
    samples.sort_by(f64::total_cmp);
    let median = (samples[5] + samples[6]) / 2.0;
    println!("median {median:.2} ms");
}
