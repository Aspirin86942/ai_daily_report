use super::*;

#[test]
fn endpoints_preserve_url_parsing_without_allowing_credentials_or_query_data() {
    for (address, allowed) in [
        ("HTTP://localhost:8000/v1", true),
        ("https://[::1]:443/v1", true),
        ("https://例子.测试/目录", true),
        ("https://example.test/path%3Fx%23fragment", true),
        ("http://", false),
        ("https://example.test:65536/v1", false),
        ("https://user@example.test/", false),
        ("https://:secret@example.test/", false),
        ("https://example.test/?", false),
        ("https://example.test/#", false),
        ("https://example.test/path?key=value", false),
        ("ftp://example.test/", false),
        ("file:///report", false),
        ("relative/v1", false),
    ] {
        assert_eq!(valid_endpoint_url(address), allowed, "{address}");
    }
}

#[test]
fn personal_lock_wait_is_exact_for_zero_and_the_hard_limit() {
    let mut recovery = Recovery {
        lock_wait_seconds: 0.0,
        model_workers: 1,
        missed_days_policy: String::new(),
        run_budget_seconds: 300,
    };
    let deadline = Instant::now() + Recovery::PERSONAL_WORK_BUDGET;
    assert_eq!(recovery.personal_lock_wait_until(deadline), Duration::ZERO);
    recovery.lock_wait_seconds = 60.0;
    assert_eq!(
        recovery.personal_lock_wait_until(deadline),
        Duration::from_secs(5)
    );
    assert_eq!(
        recovery.personal_lock_wait_until(Instant::now()),
        Duration::ZERO
    );
}
