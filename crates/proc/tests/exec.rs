//! execve: backend delegation, CLOEXEC, exec-time signal/TLS rules, error
//! atomicity.

use rkos_proc::{
    exec_image, fork_process, Errno, ExecBackend, ExecFdTable, LoadedImage, ProcessTable, Signal,
    SignalAction, State, CLONE_VFORK, CLONE_VM, MAX_ARG_BYTES, MAX_ARG_STRLEN, PID_INIT,
    SIGCHLD_NUMBER,
};

const CHLD: u64 = SIGCHLD_NUMBER as u64;

#[derive(Default)]
struct MockBackend {
    calls: Vec<(String, Vec<String>, Vec<String>)>,
    image: Option<LoadedImage>,
    error: Option<Errno>,
}

impl MockBackend {
    fn with_image(entry: u64, sp: u64) -> Self {
        Self {
            calls: Vec::new(),
            image: Some(LoadedImage {
                entry,
                sp,
                argp: 0x1000,
                envp: 0x2000,
                auxv: 0x3000,
                phdr: 0x40,
                phent: 56,
                phnum: 4,
                base: 0x4000_0000,
                tls: 0x5000,
            }),
            error: None,
        }
    }

    fn failing(err: Errno) -> Self {
        Self {
            calls: Vec::new(),
            image: None,
            error: Some(err),
        }
    }
}

impl ExecBackend for MockBackend {
    fn load(&mut self, path: &str, argv: &[&str], envp: &[&str]) -> Result<LoadedImage, Errno> {
        self.calls.push((
            path.to_string(),
            argv.iter().map(|arg| arg.to_string()).collect(),
            envp.iter().map(|arg| arg.to_string()).collect(),
        ));
        match self.error {
            Some(err) => Err(err),
            None => match self.image {
                Some(image) => Ok(image),
                None => Ok(LoadedImage::default()),
            },
        }
    }
}

#[derive(Default)]
struct MockFds {
    cloexec: usize,
    calls: usize,
}

impl ExecFdTable for MockFds {
    fn close_on_exec(&mut self) -> usize {
        self.calls += 1;
        self.cloexec
    }
}

/// A table with an init process that has enough state to show what exec resets.
fn boot() -> ProcessTable {
    let mut table = ProcessTable::bootstrap();
    {
        let init = table.get_mut(PID_INIT).expect("init");
        init.tls = 0xabc;
        init.robust_list = 0x1234;
        init.clear_child_tid = 0x99;
        init.stack = 0x7000;
        init.pending_signals = Signal::SigPipe.bit();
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
    table
}

#[test]
fn exec_loads_through_the_backend_and_resets_process_state() {
    let mut table = boot();
    let mut backend = MockBackend::with_image(0x4000, 0x8000);
    let mut fds = MockFds {
        cloexec: 3,
        calls: 0,
    };

    let report = exec_image(
        &mut table,
        PID_INIT,
        "/bin/true",
        &["true", "--flag"],
        &["LANG=C"],
        &mut backend,
        Some(&mut fds),
    )
    .expect("exec");

    assert_eq!(report.pid, PID_INIT);
    assert_eq!(report.image.entry, 0x4000);
    assert_eq!(report.closed_fds, 3);
    assert_eq!(report.wake_vfork, None);
    assert_eq!(fds.calls, 1);

    assert_eq!(backend.calls.len(), 1);
    let (path, argv, envp) = &backend.calls[0];
    assert_eq!(path, "/bin/true");
    assert_eq!(argv, &["true".to_string(), "--flag".to_string()]);
    assert_eq!(envp, &["LANG=C".to_string()]);

    let proc = table.get(PID_INIT).expect("init");
    assert_eq!(proc.state, State::Ready);
    assert_eq!(proc.pending_signals, 0, "pending signals are discarded");
    assert!(
        proc.signals.is_default(Signal::SigTerm),
        "caught signals fall back to SIG_DFL"
    );
    assert!(
        proc.signals.is_ignored(Signal::SigChld),
        "ignored signals stay ignored"
    );
    assert!(
        proc.signals.is_blocked(Signal::SigInt),
        "the blocked mask survives exec"
    );
    assert_eq!(proc.tls, 0, "TPIDR_EL0 is zeroed, the loader sets it");
    assert_eq!(proc.robust_list, 0);
    assert_eq!(proc.clear_child_tid, 0);
    assert_eq!(proc.stack, 0x8000);
    assert_eq!(proc.exit_code, 0);
    assert_eq!(proc.term_signal, None);
}

#[test]
fn a_failing_backend_leaves_the_process_untouched() {
    let mut table = boot();
    let mut backend = MockBackend::failing(Errno::NoEnt);
    let mut fds = MockFds::default();

    assert_eq!(
        exec_image(
            &mut table,
            PID_INIT,
            "/missing",
            &[],
            &[],
            &mut backend,
            Some(&mut fds)
        ),
        Err(Errno::NoEnt)
    );
    assert_eq!(
        fds.calls, 0,
        "descriptors are only closed after a successful load"
    );

    let proc = table.get(PID_INIT).expect("init");
    assert_eq!(proc.tls, 0xabc);
    assert_eq!(proc.robust_list, 0x1234);
    assert_eq!(proc.clear_child_tid, 0x99);
    assert_eq!(proc.stack, 0x7000);
    assert_eq!(proc.pending_signals, Signal::SigPipe.bit());
    assert_eq!(proc.signals.action(Signal::SigTerm).handler, 0x4000);
    assert!(proc.signals.is_blocked(Signal::SigInt));
}

#[test]
fn an_image_without_an_entry_point_is_rejected() {
    let mut table = boot();
    let mut backend = MockBackend::with_image(0, 0x8000);
    let mut fds = MockFds {
        cloexec: 1,
        calls: 0,
    };

    assert_eq!(
        exec_image(
            &mut table,
            PID_INIT,
            "/bin/bad",
            &[],
            &[],
            &mut backend,
            Some(&mut fds)
        ),
        Err(Errno::NoExec)
    );
    assert_eq!(fds.calls, 0);
    assert_eq!(table.get(PID_INIT).expect("init").tls, 0xabc);
}

#[test]
fn a_misaligned_stack_is_rejected() {
    let mut table = boot();
    let mut backend = MockBackend::with_image(0x4000, 0x8001);
    assert_eq!(
        exec_image(
            &mut table,
            PID_INIT,
            "/bin/bad",
            &[],
            &[],
            &mut backend,
            None
        ),
        Err(Errno::Inval)
    );
    assert_eq!(table.get(PID_INIT).expect("init").stack, 0x7000);
}

#[test]
fn an_empty_path_or_a_missing_process_is_rejected() {
    let mut table = boot();
    let mut backend = MockBackend::with_image(0x4000, 0x8000);

    assert_eq!(
        exec_image(&mut table, PID_INIT, "", &[], &[], &mut backend, None),
        Err(Errno::NoEnt)
    );
    assert_eq!(
        exec_image(&mut table, 999, "/bin/true", &[], &[], &mut backend, None),
        Err(Errno::Srch)
    );
    assert!(
        backend.calls.is_empty(),
        "nothing is loaded for invalid calls"
    );
}

#[test]
fn a_zombie_cannot_exec() {
    let mut table = boot();
    table.set_state(PID_INIT, State::Zombie);
    let mut backend = MockBackend::with_image(0x4000, 0x8000);

    assert_eq!(
        exec_image(
            &mut table,
            PID_INIT,
            "/bin/true",
            &[],
            &[],
            &mut backend,
            None
        ),
        Err(Errno::Srch)
    );
    assert!(backend.calls.is_empty());
}

#[test]
fn oversized_arguments_are_rejected_before_loading() {
    let mut table = boot();
    let mut backend = MockBackend::with_image(0x4000, 0x8000);

    let too_long = "x".repeat(MAX_ARG_STRLEN + 1);
    assert_eq!(
        exec_image(
            &mut table,
            PID_INIT,
            "/bin/true",
            &[too_long.as_str()],
            &[],
            &mut backend,
            None
        ),
        Err(Errno::TooBig)
    );

    // 20 x 120 KiB is more than the 2 MiB ARG_MAX.
    const _: () = assert!(20 * 120 * 1024 > MAX_ARG_BYTES);
    let chunk = "y".repeat(120 * 1024);
    let many: Vec<&str> = std::iter::repeat_n(chunk.as_str(), 20).collect();
    assert_eq!(
        exec_image(
            &mut table,
            PID_INIT,
            "/bin/true",
            &many,
            &[],
            &mut backend,
            None
        ),
        Err(Errno::TooBig)
    );

    assert!(backend.calls.is_empty());
}

#[test]
fn exec_wakes_a_vfork_parent() {
    let mut table = boot();
    let child =
        fork_process(&mut table, PID_INIT, CHLD | CLONE_VFORK | CLONE_VM, 0, 0).expect("vfork");
    let mut backend = MockBackend::with_image(0x4000, 0x8000);

    let report = exec_image(
        &mut table,
        child,
        "/bin/true",
        &["true"],
        &[],
        &mut backend,
        None,
    )
    .expect("exec");

    assert_eq!(report.wake_vfork, Some(PID_INIT));
    assert_eq!(table.get(child).expect("child").vfork_parent, None);
    assert_eq!(table.get(child).expect("child").state, State::Ready);
}

#[test]
fn exec_without_a_fd_table_reports_zero_closed_descriptors() {
    let mut table = boot();
    let mut backend = MockBackend::with_image(0x4000, 0x8000);
    let report = exec_image(
        &mut table,
        PID_INIT,
        "/bin/true",
        &[],
        &[],
        &mut backend,
        None,
    )
    .expect("exec");
    assert_eq!(report.closed_fds, 0);
}

#[test]
fn the_default_image_is_not_an_executable() {
    // A backend that returns `LoadedImage::default()` has entry == 0 and must be
    // treated as ENOEXEC rather than jumping to address zero.
    let mut table = boot();
    let mut backend = MockBackend {
        calls: Vec::new(),
        image: None,
        error: None,
    };
    assert_eq!(
        exec_image(
            &mut table,
            PID_INIT,
            "/bin/empty",
            &[],
            &[],
            &mut backend,
            None
        ),
        Err(Errno::NoExec)
    );
}
