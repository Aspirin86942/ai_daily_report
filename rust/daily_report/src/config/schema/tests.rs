use super::*;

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
