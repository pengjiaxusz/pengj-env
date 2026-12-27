mod self_healing_e2e;
mod support;
mod zero_downtime_handover;

#[test]
fn e2e_child_worker_entry() {
    support::run_child_worker_if_requested();
}
