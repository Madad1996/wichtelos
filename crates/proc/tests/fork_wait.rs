//! fork/clone, exit, SIGCHLD and wait4, with a mocked address space.

use std::cell::RefCell;
use std::rc::Rc;

use rkos_proc::{
    encode_exit_status, encode_signal_status, exit_process, fork_into_space, fork_process,
    fork_with_space, send_signal, sigchld_pending, terminate_process, validate_clone_flags, wait4,
    wcoredump, wexitstatus, wifexited, wifsignaled, wtermsig, AddressSpace, Errno, ProcessTable,
    Signal, SignalAction, State, WaitResult, CLONE_CHILD_CLEARTID, CLONE_FILES, CLONE_SETTLS,
    CLONE_SIGHAND, CLONE_THREAD, CLONE_VFORK, CLONE_VM, PID_IDLE, PID_INIT, SIGCHLD_NUMBER,
    WNOHANG,
};

/// `SIGCHLD` as it appears in the low byte of the clone flags.
const CHLD: u64 = SIGCHLD_NUMBER as u64;

type Log = Rc<RefCell<Vec<String>>>;

/// A stand-in for the runner's page-table implementation.
struct MockSpace {
    name: &'static str,
    log: Log,
    fail_clone: bool,
    fail_from: bool,
}

impl MockSpace {
    fn new(name: &'static str, log: &Log) -> Self {
        Self {
            name,
            log: Rc::clone(log),
            fail_clone: false,
            fail_from: false,
        }
    }
}

impl AddressSpace for MockSpace {
    fn clone_for_child(&mut self) -> Result<Box<dyn AddressSpace>, Errno> {
        self.log.borrow_mut().push(format!("clone:{}", self.name));
        if self.fail_clone {
            return Err(Errno::NoMem);
        }
        Ok(Box::new(MockSpace {
            name: "child",
            log: Rc::clone(&self.log),
            fail_clone: false,
            fail_from: false,
        }))
    }

    fn fork_from(&mut self, _parent: &dyn AddressSpace) -> Result<(), Errno> {
        self.log.borrow_mut().push(format!("from:{}", self.name));
        if self.fail_from {
            Err(Errno::NoMem)
        } else {
            Ok(())
        }
    }
}

fn boot() -> ProcessTable {
    let mut table = ProcessTable::bootstrap();
    {
        let init = table.get_mut(PID_INIT).expect("init");
        init.address_space_id = 100;
        init.fd_table_owner = 200;
    }
    table
}

#[test]
fn fork_creates_a_child_with_its_own_resources() {
    let mut table = boot();
    let child = fork_process(&mut table, PID_INIT, CHLD, 0, 0).expect("fork");

    assert_eq!(child, 2);
    let parent = table.get(PID_INIT).expect("init").clone();
    let proc = table.get(child).expect("child");

    assert_eq!(proc.ppid, PID_INIT);
    assert_eq!(proc.state, State::Ready);
    assert_ne!(proc.address_space_id, parent.address_space_id);
    assert_ne!(proc.fd_table_owner, parent.fd_table_owner);
    assert_ne!(proc.address_space_id, proc.fd_table_owner);
    assert_eq!(proc.pending_signals, 0);
    assert_eq!(proc.exit_signal, SIGCHLD_NUMBER);
    assert_eq!(proc.tls, parent.tls);
    assert_eq!(proc.robust_list, 0);
    assert_eq!(proc.vfork_parent, None);
}

#[test]
fn clone_files_shares_the_descriptor_table_only() {
    let mut table = boot();
    let child = fork_process(&mut table, PID_INIT, CHLD | CLONE_FILES, 0, 0).expect("fork");
    let proc = table.get(child).expect("child");

    assert_eq!(proc.fd_table_owner, 200, "CLONE_FILES shares the table");
    assert_ne!(
        proc.address_space_id, 100,
        "the address space is still copied"
    );
}

#[test]
fn clone_vm_shares_the_address_space_without_copying() {
    let mut table = boot();
    let child = fork_process(&mut table, PID_INIT, CHLD | CLONE_VM, 0, 0).expect("fork");
    let proc = table.get(child).expect("child");

    assert_eq!(
        proc.address_space_id, 100,
        "CLONE_VM shares the page tables"
    );
    assert_ne!(
        proc.fd_table_owner, 200,
        "the descriptor table is still copied"
    );
}

#[test]
fn clone_thread_shares_vm_files_and_robust_list() {
    let mut table = boot();
    table.get_mut(PID_INIT).expect("init").robust_list = 0xdead_0000;

    let child = fork_process(
        &mut table,
        PID_INIT,
        CLONE_THREAD | CLONE_VM | CLONE_FILES,
        0,
        0,
    )
    .expect("thread");
    let proc = table.get(child).expect("thread");

    assert_eq!(proc.address_space_id, 100);
    assert_eq!(proc.fd_table_owner, 200);
    assert_eq!(proc.robust_list, 0xdead_0000);
    assert_eq!(proc.exit_signal, 0, "a thread has no exit signal");
    assert_ne!(proc.pid, PID_INIT, "threads get their own task entry");
}

#[test]
fn clone_thread_requires_vm_and_no_exit_signal() {
    let mut table = boot();

    assert_eq!(
        fork_process(&mut table, PID_INIT, CLONE_THREAD | CHLD, 0, 0),
        Err(Errno::Inval),
        "CLONE_THREAD without CLONE_VM"
    );
    assert_eq!(
        fork_process(&mut table, PID_INIT, CLONE_THREAD | CLONE_VM | CHLD, 0, 0),
        Err(Errno::Inval),
        "CLONE_THREAD with an exit signal"
    );
    assert_eq!(
        fork_process(
            &mut table,
            PID_INIT,
            CLONE_THREAD | CLONE_VM | CLONE_VFORK,
            0,
            0
        ),
        Err(Errno::Inval),
        "CLONE_VFORK cannot be combined with CLONE_THREAD"
    );
    assert_eq!(
        fork_process(&mut table, PID_INIT, CHLD | CLONE_SIGHAND, 0, 0),
        Err(Errno::Inval),
        "CLONE_SIGHAND requires CLONE_VM"
    );
    assert!(table.get(2).is_none(), "no child may be left behind");
}

#[test]
fn clone_settls_and_stack_are_stored() {
    let mut table = boot();
    table.get_mut(PID_INIT).expect("init").tls = 0x1111;
    table.get_mut(PID_INIT).expect("init").stack = 0x7000;

    let with_tls =
        fork_process(&mut table, PID_INIT, CHLD | CLONE_SETTLS, 0x8000, 0x2222).expect("fork");
    let proc = table.get(with_tls).expect("child");
    assert_eq!(proc.tls, 0x2222);
    assert_eq!(proc.stack, 0x8000);

    let inherited = fork_process(&mut table, PID_INIT, CHLD, 0, 0x9999).expect("fork");
    let proc = table.get(inherited).expect("child");
    assert_eq!(proc.tls, 0x1111, "TLS is inherited without CLONE_SETTLS");
    assert_eq!(proc.stack, 0x7000, "a zero stack inherits the parent's");
}

#[test]
fn misaligned_stack_is_rejected() {
    let mut table = boot();
    assert_eq!(
        fork_process(&mut table, PID_INIT, CHLD, 0x8001, 0),
        Err(Errno::Inval)
    );
    assert_eq!(table.len(), 2);
}

#[test]
fn unknown_flags_are_ignored() {
    let mut table = boot();
    let child = fork_process(&mut table, PID_INIT, CHLD | (1 << 40), 0, 0).expect("fork");
    assert!(table.get(child).is_some());
    assert_eq!(validate_clone_flags(CHLD | (1 << 40), 0), Ok(()));
}

#[test]
fn fork_of_an_unknown_or_zombie_parent_fails() {
    let mut table = boot();
    assert_eq!(fork_process(&mut table, 77, CHLD, 0, 0), Err(Errno::Srch));

    table.set_state(PID_INIT, State::Zombie);
    assert_eq!(
        fork_process(&mut table, PID_INIT, CHLD, 0, 0),
        Err(Errno::Srch)
    );
    assert_eq!(table.len(), 2);
}

#[test]
fn the_child_clears_pending_signals_but_inherits_dispositions() {
    let mut table = boot();
    {
        let init = table.get_mut(PID_INIT).expect("init");
        init.raise_signal(Signal::SigPipe);
        init.signals
            .set_action(
                Signal::SigTerm,
                SignalAction {
                    handler: 0x4000,
                    ..SignalAction::DFL
                },
            )
            .expect("handler");
        init.signals
            .set_action(Signal::SigChld, SignalAction::IGN)
            .expect("ignore");
        init.signals.block(Signal::SigInt);
    }

    let child = fork_process(&mut table, PID_INIT, CHLD, 0, 0).expect("fork");
    let proc = table.get(child).expect("child");
    assert_eq!(proc.pending_signals, 0, "pending signals are not inherited");
    assert_eq!(proc.signals.action(Signal::SigTerm).handler, 0x4000);
    assert!(proc.signals.is_ignored(Signal::SigChld));
    assert!(proc.signals.is_blocked(Signal::SigInt));
}

#[test]
fn clear_child_tid_is_the_callers_job_and_the_exit_report_carries_it() {
    let mut table = boot();
    let child =
        fork_process(&mut table, PID_INIT, CHLD | CLONE_CHILD_CLEARTID, 0, 0).expect("fork");
    assert_eq!(
        table.get(child).expect("child").clear_child_tid,
        0,
        "clone(2) passes ctid separately; the caller stores it"
    );
    table.get_mut(child).expect("child").clear_child_tid = 0x9000;

    let report = exit_process(&mut table, child, 0).expect("exit");
    assert_eq!(report.clear_child_tid, 0x9000);
}

#[test]
fn vfork_records_the_parent_and_the_exit_reports_it() {
    let mut table = boot();
    let child =
        fork_process(&mut table, PID_INIT, CHLD | CLONE_VFORK | CLONE_VM, 0, 0).expect("vfork");
    assert_eq!(
        table.get(child).expect("child").vfork_parent,
        Some(PID_INIT)
    );

    let report = exit_process(&mut table, child, 0).expect("exit");
    assert_eq!(report.wake_vfork, Some(PID_INIT));
    assert_eq!(table.get(child).expect("zombie").vfork_parent, None);
}

#[test]
fn exit_turns_the_process_into_a_zombie_and_sends_sigchld() {
    let mut table = boot();
    let child = fork_process(&mut table, PID_INIT, CHLD, 0, 0).expect("fork");

    let report = exit_process(&mut table, child, 5).expect("exit");
    assert_eq!(report.pid, child);
    assert_eq!(report.parent, Some(PID_INIT));
    assert!(report.sigchld_sent);
    assert!(sigchld_pending(&table, PID_INIT));
    assert_eq!(
        table.get(PID_INIT).expect("init").pending_signal(),
        Some(u64::from(SIGCHLD_NUMBER))
    );

    let zombie = table.get(child).expect("zombie");
    assert_eq!(zombie.state, State::Zombie);
    assert_eq!(zombie.exit_code, 5);
    assert_eq!(zombie.term_signal, None);
    assert_eq!(zombie.pending_signals, 0);
    assert_eq!(zombie.wait_status(), 5 << 8);
    assert!(zombie.is_zombie());
}

#[test]
fn exit_without_an_exit_signal_sends_nothing() {
    let mut table = boot();
    let child = fork_process(&mut table, PID_INIT, 0, 0, 0).expect("fork");
    let report = exit_process(&mut table, child, 0).expect("exit");

    assert!(!report.sigchld_sent);
    assert!(!sigchld_pending(&table, PID_INIT));
}

#[test]
fn exit_reparents_the_children() {
    let mut table = boot();
    let parent = fork_process(&mut table, PID_INIT, CHLD, 0, 0).expect("fork");
    let child = fork_process(&mut table, parent, CHLD, 0, 0).expect("fork");

    let report = exit_process(&mut table, parent, 1).expect("exit");
    assert_eq!(report.reparented, vec![child]);
    assert_eq!(table.get(child).expect("child").ppid, PID_INIT);
    assert!(table.children_of(PID_INIT).contains(&child));
}

#[test]
fn exiting_twice_fails() {
    let mut table = boot();
    let child = fork_process(&mut table, PID_INIT, CHLD, 0, 0).expect("fork");
    assert!(exit_process(&mut table, child, 0).is_ok());
    assert_eq!(exit_process(&mut table, child, 0), Err(Errno::Srch));
    assert_eq!(exit_process(&mut table, 999, 0), Err(Errno::Srch));
}

#[test]
fn the_idle_task_has_no_parent_signal() {
    let mut table = ProcessTable::bootstrap();
    let report = exit_process(&mut table, PID_IDLE, 0).expect("idle exit");
    assert_eq!(report.parent, None);
    assert!(!report.sigchld_sent);
}

#[test]
fn terminate_encodes_a_signal_death() {
    let mut table = boot();
    let child = fork_process(&mut table, PID_INIT, CHLD, 0, 0).expect("fork");
    let report = terminate_process(&mut table, child, Signal::SigSegv).expect("kill");

    assert!(report.sigchld_sent);
    let zombie = table.get(child).expect("zombie");
    assert_eq!(zombie.term_signal, Some(Signal::SigSegv));
    assert!(zombie.core_dumped);

    let status = zombie.wait_status();
    assert!(wifsignaled(status));
    assert!(!wifexited(status));
    assert_eq!(wtermsig(status), 11);
    assert!(wcoredump(status));

    let child2 = fork_process(&mut table, PID_INIT, CHLD, 0, 0).expect("fork");
    terminate_process(&mut table, child2, Signal::SigTerm).expect("kill");
    let status = table.get(child2).expect("zombie").wait_status();
    assert_eq!(wtermsig(status), 15);
    assert!(!wcoredump(status));
}

#[test]
fn wait_status_encoding_matches_linux() {
    assert_eq!(encode_exit_status(0), 0);
    assert_eq!(encode_exit_status(42), 42 << 8);
    assert_eq!(encode_exit_status(255), 255 << 8);

    let status = encode_signal_status(9, false);
    assert_eq!(status, 9);
    assert!(wifsignaled(status));
    assert_eq!(wtermsig(status), 9);
    assert!(!wcoredump(status));

    let core = encode_signal_status(11, true);
    assert_eq!(core, 11 | 0x80);
    assert!(wcoredump(core));

    assert!(wifexited(encode_exit_status(1)));
    assert_eq!(wexitstatus(encode_exit_status(1)), 1);
}

#[test]
fn wait4_needs_a_child() {
    let mut table = boot();
    assert_eq!(wait4(&mut table, PID_INIT, -1, WNOHANG), Err(Errno::Child));
    assert_eq!(wait4(&mut table, 999, -1, 0), Err(Errno::Srch));
}

#[test]
fn wait4_reports_would_block_for_a_live_child() {
    let mut table = boot();
    let child = fork_process(&mut table, PID_INIT, CHLD, 0, 0).expect("fork");

    assert_eq!(
        wait4(&mut table, PID_INIT, child as i32, WNOHANG),
        Ok(WaitResult::WouldBlock)
    );
    assert_eq!(
        wait4(&mut table, PID_INIT, -1, 0),
        Ok(WaitResult::WouldBlock),
        "without WNOHANG the syscall layer blocks and retries"
    );
    assert!(table.get(child).is_some());
}

#[test]
fn wait4_reaps_the_zombie_and_forgets_the_child() {
    let mut table = boot();
    let child = fork_process(&mut table, PID_INIT, CHLD, 0, 0).expect("fork");
    exit_process(&mut table, child, 7).expect("exit");

    let result = wait4(&mut table, PID_INIT, -1, WNOHANG).expect("wait4");
    assert_eq!(
        result,
        WaitResult::Reaped {
            pid: child,
            status: 7 << 8
        }
    );
    assert!(table.get(child).is_none(), "the zombie is gone");
    assert!(!table.children_of(PID_INIT).contains(&child));
    assert_eq!(wait4(&mut table, PID_INIT, -1, WNOHANG), Err(Errno::Child));
}

#[test]
fn wait4_can_select_a_specific_child() {
    let mut table = boot();
    let first = fork_process(&mut table, PID_INIT, CHLD, 0, 0).expect("fork");
    let second = fork_process(&mut table, PID_INIT, CHLD, 0, 0).expect("fork");
    exit_process(&mut table, second, 2).expect("exit second");

    assert_eq!(
        wait4(&mut table, PID_INIT, first as i32, WNOHANG),
        Ok(WaitResult::WouldBlock),
        "the first child is still alive"
    );
    assert_eq!(
        wait4(&mut table, PID_INIT, second as i32, WNOHANG),
        Ok(WaitResult::Reaped {
            pid: second,
            status: 2 << 8
        })
    );
    assert!(table.get(first).is_some());
}

#[test]
fn wait4_pid_zero_means_any_child() {
    let mut table = boot();
    let child = fork_process(&mut table, PID_INIT, CHLD, 0, 0).expect("fork");
    exit_process(&mut table, child, 0).expect("exit");
    assert_eq!(
        wait4(&mut table, PID_INIT, 0, WNOHANG),
        Ok(WaitResult::Reaped {
            pid: child,
            status: 0
        })
    );
}

#[test]
fn wait4_rejects_process_group_waiting() {
    let mut table = boot();
    fork_process(&mut table, PID_INIT, CHLD, 0, 0).expect("fork");
    assert_eq!(wait4(&mut table, PID_INIT, -2, 0), Err(Errno::NoSys));
}

#[test]
fn fork_with_space_clones_through_the_trait() {
    let mut table = boot();
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let mut space = MockSpace::new("parent", &log);

    let forked = fork_with_space(&mut table, PID_INIT, CHLD, 0, 0, &mut space).expect("fork");
    assert_eq!(forked.pid, 2);
    assert!(forked.space.is_some());
    assert_eq!(
        table.get(forked.pid).expect("child").address_space_id,
        1,
        "the child got a fresh address-space id"
    );
    assert_eq!(log.borrow().as_slice(), &["clone:parent".to_string()]);
}

#[test]
fn fork_with_space_skips_the_clone_for_shared_vm() {
    let mut table = boot();
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let mut space = MockSpace::new("parent", &log);

    let forked =
        fork_with_space(&mut table, PID_INIT, CHLD | CLONE_VM, 0, 0, &mut space).expect("fork");
    assert_eq!(forked.pid, 2);
    assert!(forked.space.is_none());
    assert!(
        log.borrow().is_empty(),
        "no clone for a shared address space"
    );
}

#[test]
fn fork_with_space_rolls_back_when_the_clone_fails() {
    let mut table = boot();
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let mut space = MockSpace::new("parent", &log);
    space.fail_clone = true;

    assert_eq!(
        fork_with_space(&mut table, PID_INIT, CHLD, 0, 0, &mut space).err(),
        Some(Errno::NoMem)
    );
    assert_eq!(table.len(), 2, "the half-created child was removed");
    assert!(table.get(2).is_none());
    assert!(table.children_of(PID_INIT).is_empty());
}

#[test]
fn fork_into_space_uses_fork_from() {
    let mut table = boot();
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let parent_space = MockSpace::new("parent", &log);
    let mut child_space = MockSpace::new("child", &log);

    let pid = fork_into_space(
        &mut table,
        PID_INIT,
        CHLD,
        0,
        0,
        &mut child_space,
        &parent_space,
    )
    .expect("fork");
    assert!(table.get(pid).is_some());
    assert_eq!(log.borrow().as_slice(), &["from:child".to_string()]);
}

#[test]
fn fork_into_space_rolls_back_when_fork_from_fails() {
    let mut table = boot();
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let parent_space = MockSpace::new("parent", &log);
    let mut child_space = MockSpace::new("child", &log);
    child_space.fail_from = true;

    assert_eq!(
        fork_into_space(
            &mut table,
            PID_INIT,
            CHLD,
            0,
            0,
            &mut child_space,
            &parent_space
        )
        .err(),
        Some(Errno::NoMem)
    );
    assert_eq!(table.len(), 2);
}

#[test]
fn send_signal_marks_a_live_process_and_drops_it_for_zombies() {
    let mut table = boot();
    let child = fork_process(&mut table, PID_INIT, CHLD, 0, 0).expect("fork");
    send_signal(&mut table, child, Signal::SigTerm).expect("send");
    assert_eq!(
        table.get(child).expect("child").pending_signal(),
        Some(Signal::SigTerm.number())
    );

    exit_process(&mut table, child, 0).expect("exit");
    assert_eq!(
        send_signal(&mut table, child, Signal::SigTerm),
        Ok(()),
        "a zombie accepts signals and drops them"
    );
    assert_eq!(
        send_signal(&mut table, 999, Signal::SigTerm),
        Err(Errno::Srch)
    );
}

#[test]
fn validate_clone_flags_accepts_plain_fork() {
    assert_eq!(validate_clone_flags(CHLD, 0), Ok(()));
    assert_eq!(
        validate_clone_flags(CHLD | CLONE_VM | CLONE_FILES | CLONE_SETTLS, 0),
        Ok(())
    );
    assert_eq!(validate_clone_flags(0, 0), Ok(()));
}
