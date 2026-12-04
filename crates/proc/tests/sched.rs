//! Scheduler: round-robin order, block/unblock, yield, state mirroring.

use rkos_proc::{ContextSwitch, Pid, ProcessTable, Scheduler, State, PID_INIT};

/// Records every `switch_to` call so the tests can assert on the dispatch order.
#[derive(Default)]
struct Recorder {
    seen: Vec<Pid>,
}

impl ContextSwitch for Recorder {
    fn switch_to(&mut self, next: Pid) {
        self.seen.push(next);
    }
}

#[test]
fn round_robin_dispatches_in_fifo_order() {
    let mut sched = Scheduler::new();
    assert!(sched.spawn(2));
    assert!(sched.spawn(3));
    assert!(sched.spawn(4));

    let mut rec = Recorder::default();
    let first = sched.schedule(&mut rec);
    let second = sched.schedule(&mut rec);
    let third = sched.schedule(&mut rec);
    let fourth = sched.schedule(&mut rec);

    assert_eq!(
        [first, second, third, fourth],
        [Some(2), Some(3), Some(4), Some(2)]
    );
    assert_eq!(rec.seen, vec![2, 3, 4, 2]);
    assert_eq!(sched.switches(), 4);
    assert_eq!(sched.current(), Some(2));
}

#[test]
fn empty_scheduler_returns_none_without_switching() {
    let mut sched = Scheduler::new();
    let mut rec = Recorder::default();
    assert_eq!(sched.schedule(&mut rec), None);
    assert_eq!(sched.current(), None);
    assert!(rec.seen.is_empty());
    assert_eq!(sched.switches(), 0);
    assert_eq!(sched.run_queue_len(), 0);
}

#[test]
fn a_single_process_is_not_switched_to_again() {
    let mut sched = Scheduler::new();
    assert!(sched.spawn(2));
    let mut rec = Recorder::default();

    assert_eq!(sched.schedule(&mut rec), Some(2));
    assert_eq!(sched.schedule(&mut rec), Some(2));
    assert_eq!(sched.schedule(&mut rec), Some(2));

    assert_eq!(sched.switches(), 1, "only the initial dispatch switches");
    assert_eq!(rec.seen, vec![2]);
}

#[test]
fn yield_moves_the_current_process_to_the_back() {
    let mut sched = Scheduler::new();
    sched.spawn(2);
    sched.spawn(3);
    let mut rec = Recorder::default();
    assert_eq!(sched.schedule(&mut rec), Some(2));

    assert_eq!(sched.yield_now(), Some(2));
    assert_eq!(sched.current(), None);
    assert_eq!(sched.runnable(), vec![3, 2]);

    assert_eq!(sched.schedule(&mut rec), Some(3));
    assert_eq!(rec.seen, vec![2, 3]);
}

#[test]
fn yield_without_a_current_process_is_a_noop() {
    let mut sched = Scheduler::new();
    sched.spawn(2);
    assert_eq!(sched.yield_now(), None);
    assert_eq!(sched.current(), None);
    assert_eq!(sched.runnable(), vec![2]);
}

#[test]
fn block_removes_a_process_until_unblocked() {
    let mut sched = Scheduler::new();
    sched.spawn(2);
    sched.spawn(3);
    let mut rec = Recorder::default();
    assert_eq!(sched.schedule(&mut rec), Some(2));

    assert!(sched.block(2));
    assert!(sched.is_blocked(2));
    assert!(!sched.is_runnable(2));
    assert_eq!(sched.current(), None);
    assert_eq!(sched.run_queue_len(), 1);

    assert_eq!(sched.schedule(&mut rec), Some(3));
    // Only 3 is runnable, so it keeps running without a redundant switch.
    assert_eq!(sched.schedule(&mut rec), Some(3));
    assert_eq!(sched.switches(), 2);

    assert!(sched.unblock(2));
    assert!(sched.is_runnable(2));
    assert_eq!(sched.runnable(), vec![2]);

    assert_eq!(sched.schedule(&mut rec), Some(2));
    assert_eq!(rec.seen, vec![2, 3, 2]);
}

#[test]
fn unblocking_a_running_process_is_a_noop() {
    let mut sched = Scheduler::new();
    sched.spawn(2);
    let mut rec = Recorder::default();
    sched.schedule(&mut rec);

    assert!(!sched.unblock(2));
    assert!(sched.is_runnable(2));
    assert!(!sched.is_blocked(2));
}

#[test]
fn blocking_a_queued_process_removes_it_from_the_queue() {
    let mut sched = Scheduler::new();
    sched.spawn(2);
    sched.spawn(3);
    assert!(sched.block(3));
    assert_eq!(sched.runnable(), vec![2]);

    let mut rec = Recorder::default();
    assert_eq!(sched.schedule(&mut rec), Some(2));
    assert_eq!(sched.schedule(&mut rec), Some(2));
    assert_eq!(rec.seen, vec![2]);
}

#[test]
fn spawn_is_idempotent() {
    let mut sched = Scheduler::new();
    assert!(sched.spawn(2));
    assert!(!sched.spawn(2));
    assert_eq!(sched.run_queue_len(), 1);

    let mut rec = Recorder::default();
    sched.schedule(&mut rec);
    assert!(!sched.spawn(2), "the current process is not queued again");
}

#[test]
fn remove_forgets_a_process_in_every_state() {
    let mut sched = Scheduler::new();
    sched.spawn(2);
    sched.spawn(3);
    sched.spawn(4);
    let mut rec = Recorder::default();
    sched.schedule(&mut rec); // 2 is current
    assert!(sched.block(4));
    assert!(sched.remove(2));
    assert_eq!(sched.current(), None);
    assert!(!sched.is_runnable(2));
    assert!(sched.remove(4));
    assert!(!sched.is_blocked(4));
    assert!(!sched.remove(99));
    assert_eq!(sched.runnable(), vec![3]);
}

#[test]
fn next_pops_the_queue_without_requeueing_the_previous_process() {
    let mut sched = Scheduler::new();
    sched.spawn(2);
    sched.spawn(3);
    assert_eq!(sched.next(), Some(2));
    assert_eq!(sched.current(), Some(2));
    assert_eq!(sched.next(), Some(3));
    assert_eq!(sched.current(), Some(3));
    assert_eq!(sched.next(), None);
    assert_eq!(sched.current(), None);
}

#[test]
fn set_state_mirrors_current_queued_and_blocked() {
    let mut table = ProcessTable::bootstrap();
    let child = table.create(PID_INIT).expect("child");
    let blocked = table.create(PID_INIT).expect("blocked child");

    let mut sched = Scheduler::new();
    sched.spawn(PID_INIT);
    sched.spawn(child);
    sched.spawn(blocked);
    assert!(sched.block(blocked));

    let mut rec = Recorder::default();
    assert_eq!(sched.schedule(&mut rec), Some(PID_INIT));
    sched.set_state(&mut table);

    assert_eq!(table.get(PID_INIT).expect("init").state, State::Running);
    assert_eq!(table.get(child).expect("child").state, State::Ready);
    assert_eq!(table.get(blocked).expect("blocked").state, State::Blocked);
}

#[test]
fn set_state_keeps_zombies_and_stopped_processes() {
    let mut table = ProcessTable::bootstrap();
    let zombie = table.create(PID_INIT).expect("zombie");
    let stopped = table.create(PID_INIT).expect("stopped");
    table.set_state(zombie, State::Zombie);
    table.set_state(stopped, State::Stopped);

    let sched = Scheduler::new();
    sched.set_state(&mut table);

    assert_eq!(table.get(zombie).expect("zombie").state, State::Zombie);
    assert_eq!(table.get(stopped).expect("stopped").state, State::Stopped);
}

#[test]
fn idle_pid_is_never_dispatched_by_default() {
    let mut sched = Scheduler::new();
    sched.spawn(PID_INIT);
    let mut rec = Recorder::default();
    assert_eq!(sched.schedule(&mut rec), Some(PID_INIT));
    assert_eq!(sched.schedule(&mut rec), Some(PID_INIT));
    assert!(!rec.seen.contains(&0));
}
