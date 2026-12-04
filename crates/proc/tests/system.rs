//! End-to-end: table + scheduler + signals through the [`System`] facade.

use rkos_proc::{
    sigchld_pending, ContextSwitch, Errno, ExecBackend, LoadedImage, Pid, Signal, SignalAction,
    State, System, WaitResult, CLONE_VFORK, CLONE_VM, PID_IDLE, PID_INIT, SIGCHLD_NUMBER, WNOHANG,
};

const CHLD: u64 = SIGCHLD_NUMBER as u64;

#[derive(Default)]
struct Recorder {
    seen: Vec<Pid>,
}

impl ContextSwitch for Recorder {
    fn switch_to(&mut self, next: Pid) {
        self.seen.push(next);
    }
}

struct Backend {
    entry: u64,
    sp: u64,
}

impl ExecBackend for Backend {
    fn load(&mut self, _path: &str, _argv: &[&str], _envp: &[&str]) -> Result<LoadedImage, Errno> {
        Ok(LoadedImage {
            entry: self.entry,
            sp: self.sp,
            ..LoadedImage::default()
        })
    }
}

#[test]
fn boot_creates_idle_and_init_and_queues_init() {
    let system = System::boot();
    assert_eq!(system.table.len(), 2);
    assert!(system.table.get(PID_IDLE).is_some());
    assert_eq!(
        system.table.get(PID_INIT).expect("init").state,
        State::Ready
    );
    assert_eq!(system.sched.runnable(), vec![PID_INIT]);
    assert!(system.sched.current().is_none());
}

#[test]
fn schedule_dispatches_init_and_marks_it_running() {
    let mut system = System::boot();
    let mut rec = Recorder::default();

    assert_eq!(system.schedule(&mut rec), Some(PID_INIT));
    assert_eq!(
        system.table.get(PID_INIT).expect("init").state,
        State::Running
    );
    assert_eq!(rec.seen, vec![PID_INIT]);
}

#[test]
fn fork_and_schedule_round_robin_between_parent_and_child() {
    let mut system = System::boot();
    let mut rec = Recorder::default();
    system.schedule(&mut rec);

    let child = system.fork(PID_INIT, CHLD, 0, 0).expect("fork");
    assert_eq!(child, 2);
    assert_eq!(system.schedule(&mut rec), Some(child));
    assert_eq!(system.schedule(&mut rec), Some(PID_INIT));
    assert_eq!(rec.seen, vec![PID_INIT, child, PID_INIT]);
}

#[test]
fn a_blocking_wait4_is_woken_by_the_child_exit() {
    let mut system = System::boot();
    let mut rec = Recorder::default();
    system.schedule(&mut rec); // init runs

    let child = system.fork(PID_INIT, CHLD, 0, 0).expect("fork");
    assert_eq!(system.wait4(PID_INIT, -1, 0), Ok(WaitResult::WouldBlock));
    assert_eq!(
        system.table.get(PID_INIT).expect("init").state,
        State::Blocked
    );
    assert!(system.sched.current().is_none());
    assert_eq!(system.schedule(&mut rec), Some(child));

    system.exit(child, 4).expect("exit");
    assert_eq!(
        system.table.get(PID_INIT).expect("init").state,
        State::Ready,
        "the parent is woken"
    );
    assert!(sigchld_pending(&system.table, PID_INIT));

    assert_eq!(
        system.wait4(PID_INIT, -1, 0),
        Ok(WaitResult::Reaped {
            pid: child,
            status: 4 << 8
        })
    );
    assert_eq!(system.schedule(&mut rec), Some(PID_INIT));
}

#[test]
fn wait4_honours_wnohang_without_blocking() {
    let mut system = System::boot();
    let mut rec = Recorder::default();
    system.schedule(&mut rec);
    let child = system.fork(PID_INIT, CHLD, 0, 0).expect("fork");

    assert_eq!(
        system.wait4(PID_INIT, -1, WNOHANG),
        Ok(WaitResult::WouldBlock)
    );
    assert_eq!(
        system.table.get(PID_INIT).expect("init").state,
        State::Running,
        "WNOHANG never blocks the caller"
    );
    assert_eq!(system.sched.current(), Some(PID_INIT));
    assert!(system.table.get(child).is_some());
}

#[test]
fn kill_with_sigterm_terminates_and_notifies_the_parent() {
    let mut system = System::boot();
    let mut rec = Recorder::default();
    system.schedule(&mut rec);
    let child = system.fork(PID_INIT, CHLD, 0, 0).expect("fork");

    system.kill(child, Signal::SigTerm).expect("kill");
    let proc = system.table.get(child).expect("child");
    assert_eq!(proc.state, State::Zombie);
    assert_eq!(proc.term_signal, Some(Signal::SigTerm));
    assert!(sigchld_pending(&system.table, PID_INIT));
    assert!(!system.sched.is_runnable(child));
}

#[test]
fn sigkill_is_the_uncatchable_default_terminate() {
    let mut system = System::boot();
    let mut rec = Recorder::default();
    system.schedule(&mut rec);
    let child = system.fork(PID_INIT, CHLD, 0, 0).expect("fork");

    system.kill(child, Signal::SigKill).expect("kill");
    assert_eq!(system.table.get(child).expect("child").state, State::Zombie);
}

#[test]
fn a_blocked_signal_stays_pending() {
    let mut system = System::boot();
    let mut rec = Recorder::default();
    system.schedule(&mut rec);
    let child = system.fork(PID_INIT, CHLD, 0, 0).expect("fork");

    system
        .table
        .get_mut(child)
        .expect("child")
        .signals
        .block(Signal::SigTerm);
    system.kill(child, Signal::SigTerm).expect("kill");

    let proc = system.table.get(child).expect("child");
    assert_eq!(proc.state, State::Ready, "a blocked signal does not kill");
    assert_eq!(proc.pending_signal(), Some(Signal::SigTerm.number()));
}

#[test]
fn a_custom_handler_keeps_the_signal_pending_for_the_runner() {
    let mut system = System::boot();
    let mut rec = Recorder::default();
    system.schedule(&mut rec);
    let child = system.fork(PID_INIT, CHLD, 0, 0).expect("fork");

    system
        .table
        .get_mut(child)
        .expect("child")
        .signals
        .set_action(
            Signal::SigTerm,
            SignalAction {
                handler: 0x4000,
                ..SignalAction::DFL
            },
        )
        .expect("handler");
    system.kill(child, Signal::SigTerm).expect("kill");

    let proc = system.table.get(child).expect("child");
    assert_eq!(proc.state, State::Ready);
    assert_eq!(proc.pending_signal(), Some(Signal::SigTerm.number()));
}

#[test]
fn ignored_signals_are_dropped() {
    let mut system = System::boot();
    let mut rec = Recorder::default();
    system.schedule(&mut rec);
    let child = system.fork(PID_INIT, CHLD, 0, 0).expect("fork");

    system.kill(child, Signal::SigChld).expect("kill");
    let proc = system.table.get(child).expect("child");
    assert_eq!(proc.state, State::Ready);
    assert_eq!(proc.pending_signals, 0);
}

#[test]
fn stop_and_continue_control_the_run_queue() {
    let mut system = System::boot();
    let mut rec = Recorder::default();
    system.schedule(&mut rec);
    let child = system.fork(PID_INIT, CHLD, 0, 0).expect("fork");

    system.kill(child, Signal::SigStop).expect("stop");
    let proc = system.table.get(child).expect("child");
    assert_eq!(proc.state, State::Stopped);
    assert!(system.sched.is_blocked(child));
    assert!(!system.sched.is_runnable(child));

    system.kill(child, Signal::SigCont).expect("continue");
    let proc = system.table.get(child).expect("child");
    assert_eq!(proc.state, State::Ready);
    assert!(system.sched.is_runnable(child));
}

#[test]
fn kill_rejects_unknown_pids_and_ignores_zombies() {
    let mut system = System::boot();
    assert_eq!(system.kill(999, Signal::SigTerm), Err(Errno::Srch));

    let mut rec = Recorder::default();
    system.schedule(&mut rec);
    let child = system.fork(PID_INIT, CHLD, 0, 0).expect("fork");
    system.exit(child, 0).expect("exit");
    assert_eq!(
        system.kill(child, Signal::SigTerm),
        Ok(()),
        "Linux accepts kill() on a zombie"
    );
    assert_eq!(system.table.get(child).expect("child").state, State::Zombie);
}

#[test]
fn vfork_blocks_the_parent_and_exec_wakes_it() {
    let mut system = System::boot();
    let mut rec = Recorder::default();
    system.schedule(&mut rec);

    let child = system
        .fork(PID_INIT, CHLD | CLONE_VFORK | CLONE_VM, 0, 0)
        .expect("vfork");
    assert!(system.sched.current().is_none(), "the parent yielded");
    assert_eq!(
        system.table.get(PID_INIT).expect("init").state,
        State::Blocked
    );
    assert_eq!(system.schedule(&mut rec), Some(child));

    let mut backend = Backend {
        entry: 0x4000,
        sp: 0x8000,
    };
    system
        .exec(child, "/bin/true", &["true"], &[], &mut backend, None)
        .expect("exec");

    assert_eq!(
        system.table.get(PID_INIT).expect("init").state,
        State::Ready
    );
    assert_eq!(system.schedule(&mut rec), Some(PID_INIT));
}

#[test]
fn the_exiting_process_loses_its_queued_slot() {
    let mut system = System::boot();
    let mut rec = Recorder::default();
    system.schedule(&mut rec);
    let child = system.fork(PID_INIT, CHLD, 0, 0).expect("fork");
    assert!(system.sched.is_runnable(child));

    system.exit(child, 0).expect("exit");
    assert!(!system.sched.is_runnable(child));
    assert_eq!(
        system.sched.current(),
        Some(PID_INIT),
        "the parent was running, the child was only queued"
    );
}

#[test]
fn reap_clears_zombies_everywhere() {
    let mut system = System::boot();
    let child = system.fork(PID_INIT, CHLD, 0, 0).expect("fork");
    system.exit(child, 2).expect("exit");

    let reaped = system.reap();
    assert_eq!(reaped, vec![(child, 2 << 8)]);
    assert!(system.table.get(child).is_none());
    assert!(!system.sched.remove(child));
}

#[test]
fn a_system_without_runnable_work_returns_none() {
    let mut system = System::boot();
    system.exit(PID_INIT, 0).expect("init exits");
    let mut rec = Recorder::default();
    assert_eq!(system.schedule(&mut rec), None);
    assert!(rec.seen.is_empty());
}

#[test]
fn exec_marks_the_running_process_as_running() {
    let mut system = System::boot();
    let mut rec = Recorder::default();
    system.schedule(&mut rec);

    let mut backend = Backend {
        entry: 0x4000,
        sp: 0x8000,
    };
    system
        .exec(PID_INIT, "/bin/true", &["true"], &[], &mut backend, None)
        .expect("exec");
    assert_eq!(
        system.table.get(PID_INIT).expect("init").state,
        State::Running
    );
    assert_eq!(system.table.get(PID_INIT).expect("init").stack, 0x8000);
}
