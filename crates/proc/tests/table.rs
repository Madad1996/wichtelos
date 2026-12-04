//! Process table: creation, parent/child links, PID recycling, zombies.

use rkos_proc::{Errno, ProcessTable, State, MAX_PROCESSES, PID_IDLE, PID_INIT};

#[test]
fn bootstrap_creates_idle_and_init() {
    let table = ProcessTable::bootstrap();
    assert_eq!(table.len(), 2);

    let idle = table.get(PID_IDLE).expect("idle task must exist");
    assert_eq!(idle.pid, 0);
    assert_eq!(idle.ppid, 0);
    assert_eq!(idle.state, State::Ready);

    let init = table.get(PID_INIT).expect("init must exist");
    assert_eq!(init.pid, 1);
    assert_eq!(init.ppid, 0);
    assert_eq!(init.state, State::Ready);
    assert_eq!(init.pending_signals, 0);
}

#[test]
fn new_table_is_empty_and_never_hands_out_reserved_pids() {
    let empty = ProcessTable::new();
    assert!(empty.is_empty());
    assert!(empty.get(PID_IDLE).is_none());
    assert!(empty.get(PID_INIT).is_none());

    // `create` needs an existing parent, so bootstrap the parent first.
    let mut table = ProcessTable::bootstrap();
    let first = table.create(PID_INIT).expect("first child");
    assert_eq!(first, 2);
    assert_ne!(first, PID_IDLE);
    assert_ne!(first, PID_INIT);
}

#[test]
fn create_links_child_to_parent() {
    let mut table = ProcessTable::bootstrap();
    let child = table.create(PID_INIT).expect("child");

    assert_eq!(child, 2);
    let proc = table.get(child).expect("child exists");
    assert_eq!(proc.ppid, PID_INIT);
    assert_eq!(proc.state, State::Ready);
    assert_eq!(table.children_of(PID_INIT), vec![child]);
    assert!(table.children_of(child).is_empty());
}

#[test]
fn create_requires_an_existing_parent() {
    let mut table = ProcessTable::bootstrap();
    assert_eq!(table.create(999), Err(Errno::Srch));
    assert_eq!(table.len(), 2);
}

#[test]
fn create_pid_rejects_duplicates() {
    let mut table = ProcessTable::bootstrap();
    assert_eq!(table.create_pid(PID_INIT, PID_IDLE), Err(Errno::Exists));
    assert_eq!(table.create_pid(7, PID_INIT), Ok(7));
    assert_eq!(table.children_of(PID_INIT), vec![7]);
}

#[test]
fn table_is_limited_to_max_processes() {
    let mut table = ProcessTable::bootstrap();
    while table.len() < MAX_PROCESSES {
        table.create(PID_INIT).expect("create below the limit");
    }
    assert_eq!(table.len(), MAX_PROCESSES);
    assert_eq!(table.create(PID_INIT), Err(Errno::Again));
}

#[test]
fn removed_pids_are_recycled() {
    let mut table = ProcessTable::bootstrap();
    let a = table.create(PID_INIT).expect("a");
    let b = table.create(PID_INIT).expect("b");
    assert_eq!((a, b), (2, 3));

    let removed = table.remove(a).expect("a must be removable");
    assert_eq!(removed.pid, a);
    assert!(table.get(a).is_none());
    assert_eq!(table.len(), 3, "idle, init and the remaining child");

    let recycled = table.create(PID_INIT).expect("recycled");
    assert_eq!(recycled, a, "the freed PID must be reused");

    let fresh = table.create(PID_INIT).expect("fresh");
    assert_ne!(fresh, a);
    assert_ne!(fresh, b);
}

#[test]
fn removing_the_parent_reparents_its_children() {
    let mut table = ProcessTable::bootstrap();
    let parent = table.create(PID_INIT).expect("parent");
    let child = table.create(parent).expect("child");
    let grandchild = table.create(child).expect("grandchild");

    assert_eq!(table.children_of(parent), vec![child]);
    assert_eq!(table.children_of(child), vec![grandchild]);

    assert!(table.remove(parent).is_some());

    // The direct child is orphaned and moves to init; the grandchild keeps its
    // own (still living) parent.
    assert_eq!(table.get(child).expect("child").ppid, PID_INIT);
    assert_eq!(table.get(grandchild).expect("grandchild").ppid, child);
    assert_eq!(table.children_of(PID_INIT), vec![child]);
    assert_eq!(table.children_of(child), vec![grandchild]);
}

#[test]
fn reap_zombies_returns_status_and_frees_pids() {
    let mut table = ProcessTable::bootstrap();
    let child = table.create(PID_INIT).expect("child");
    table.set_state(child, State::Zombie);
    table.get_mut(child).expect("child").exit_code = 3;

    let reaped = table.reap_zombies();
    assert_eq!(reaped, vec![(child, 3 << 8)]);
    assert!(table.get(child).is_none());
    assert_eq!(table.len(), 2);
    assert!(table.zombies().is_empty());
    assert!(table.reap_zombies().is_empty());
}

#[test]
fn zombies_are_listed_by_pid() {
    let mut table = ProcessTable::bootstrap();
    let a = table.create(PID_INIT).expect("a");
    let b = table.create(PID_INIT).expect("b");
    table.set_state(b, State::Zombie);
    table.set_state(a, State::Zombie);
    assert_eq!(table.zombies(), vec![a, b]);
}

#[test]
fn process_states_report_runnability() {
    let mut table = ProcessTable::bootstrap();
    let child = table.create(PID_INIT).expect("child");
    let proc = table.get_mut(child).expect("child");

    assert!(proc.state.is_runnable());
    assert!(!proc.is_zombie());

    proc.state = State::Blocked;
    assert!(!proc.is_runnable());
    assert!(proc.state.is_blocked());

    proc.state = State::Stopped;
    assert!(!proc.is_runnable());

    proc.state = State::Zombie;
    assert!(proc.is_zombie());
    assert!(!proc.is_runnable());
}

#[test]
fn shared_ids_are_unique_and_monotonic() {
    let mut table = ProcessTable::bootstrap();
    let first = table.alloc_address_space_id();
    let second = table.alloc_fd_table_id();
    let third = table.alloc_id();

    assert!(first > 0);
    assert_ne!(first, second);
    assert_ne!(second, third);
    assert!(third > second);
}

#[test]
fn fork_bookkeeping_uses_distinct_ids() {
    use rkos_proc::fork_process;
    use rkos_proc::SIGCHLD_NUMBER;

    let mut table = ProcessTable::bootstrap();
    {
        let init = table.get_mut(PID_INIT).expect("init");
        init.address_space_id = 100;
        init.fd_table_owner = 200;
    }
    let child = fork_process(&mut table, PID_INIT, u64::from(SIGCHLD_NUMBER), 0, 0)
        .expect("fork bookkeeping");
    let proc = table.get(child).expect("child");
    assert_ne!(proc.address_space_id, 100);
    assert_ne!(proc.fd_table_owner, 200);
    assert_ne!(proc.address_space_id, proc.fd_table_owner);
}

#[test]
fn unknown_pids_are_absent() {
    let mut table = ProcessTable::bootstrap();
    assert!(table.get(1234).is_none());
    assert!(table.get_mut(1234).is_none());
    assert!(table.remove(1234).is_none());
    assert!(!table.set_state(1234, State::Blocked));
    assert!(table.children_of(1234).is_empty());
}
