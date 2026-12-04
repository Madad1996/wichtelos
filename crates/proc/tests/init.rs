//! `/init` start and fork/execve of userland programmes from a real ustar
//! initramfs.
//!
//! The archive is built with `rkos-initramfs`, the same crate the kernel uses
//! for `/init` and the app binaries, so the tests exercise the real path:
//!
//! ```text
//! archive ──lookup(path)──► ELF bytes ──► ExecBackend ──► LoadedImage
//!                                                         │
//!     System::start_init("/init")  /  System::exec(child, "/bin/app")
//! ```
//!
//! Only the ELF loader is a test double here — it belongs to the EL0 runner
//! (`crates/usermode`), not to the process layer. Everything else (process
//! table, scheduler, signals, `wait4`, zombie reaping) is the production code.

use rkos_initramfs::{build, ArchiveEntry, InitRamFs};
use rkos_proc::{
    sigchld_pending, wexitstatus, wifexited, wifsignaled, wtermsig, ContextSwitch, Errno,
    ExecBackend, ExecFdTable, LoadedImage, Pid, Signal, State, System, WaitResult, CLONE_VM,
    PID_IDLE, PID_INIT, SIGCHLD_NUMBER, WNOHANG,
};

/// `SIGCHLD` as it appears in the low byte of the clone flags.
const CHLD: u64 = SIGCHLD_NUMBER as u64;

/// Where the EL0 runner puts the initial user stack (same value the kernel glue
/// uses for AArch64 Linux).
const USER_STACK_TOP: u64 = 0x3F_0000_0000;

#[derive(Default)]
struct Recorder {
    seen: Vec<Pid>,
}

impl ContextSwitch for Recorder {
    fn switch_to(&mut self, next: Pid) {
        self.seen.push(next);
    }
}

/// A structurally valid ELF64/AArch64 image, enough for a loader to find the
/// machine type and the entry point.
fn elf_image(entry: u64) -> Vec<u8> {
    let mut image = vec![0u8; 64];
    image[..4].copy_from_slice(b"\x7fELF");
    image[4] = 2; // ELFCLASS64
    image[5] = 1; // ELFDATA2LSB
    image[6] = 1; // EV_CURRENT
    image[16] = 2; // ET_EXEC
    image[18] = 183; // EM_AARCH64 (little endian: 0xb7, 0x00)
    image[20] = 1; // EV_CURRENT
    image[24..32].copy_from_slice(&entry.to_le_bytes());
    image
}

/// The bits of an ELF loader the process layer depends on: machine and entry.
fn parse_elf_entry(bytes: &[u8]) -> Result<u64, Errno> {
    if bytes.len() < 64 || !bytes.starts_with(b"\x7fELF") {
        return Err(Errno::NoExec);
    }
    if bytes.get(4) != Some(&2) || bytes.get(5) != Some(&1) {
        return Err(Errno::NoExec);
    }
    let machine = bytes
        .get(18..20)
        .map(|raw| u16::from_le_bytes([raw[0], raw[1]]));
    if machine != Some(183) {
        return Err(Errno::NoExec);
    }
    let mut raw = [0u8; 8];
    match bytes.get(24..32) {
        Some(entry) => raw.copy_from_slice(entry),
        None => return Err(Errno::NoExec),
    }
    Ok(u64::from_le_bytes(raw))
}

/// Stand-in for the runner's `ExecBackend`: resolves the path in the initramfs
/// and reports where the loaded image starts.
struct InitramfsBackend<'a> {
    image: &'a [u8],
    loads: Vec<(String, Vec<String>)>,
}

impl<'a> InitramfsBackend<'a> {
    fn new(image: &'a [u8]) -> Self {
        Self {
            image,
            loads: Vec::new(),
        }
    }
}

impl ExecBackend for InitramfsBackend<'_> {
    fn load(&mut self, path: &str, argv: &[&str], _envp: &[&str]) -> Result<LoadedImage, Errno> {
        self.loads.push((
            path.to_string(),
            argv.iter().map(|arg| arg.to_string()).collect(),
        ));
        let ram = InitRamFs::new(self.image).ok_or(Errno::NoExec)?;
        let bytes = ram.lookup(path).ok_or(Errno::NoEnt)?;
        let entry = parse_elf_entry(bytes)?;
        Ok(LoadedImage {
            entry,
            sp: USER_STACK_TOP,
            ..LoadedImage::default()
        })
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

/// Build a real ustar archive from `(path, contents)` pairs.
fn initramfs(files: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let entries: Vec<ArchiveEntry<'_>> = files
        .iter()
        .map(|(path, data)| ArchiveEntry::executable(path, data.as_slice()))
        .collect();
    build(&entries)
}

/// Boot a system whose PID 1 already owns an address space and a descriptor
/// table, like the kernel glue does before `start_init`.
fn boot_with_init(space: u64, fds: u64) -> System {
    let mut system = System::boot();
    system.attach_init(space, fds).expect("attach init");
    system
}

#[test]
fn init_starts_from_the_initramfs() {
    let archive = initramfs(&[
        ("/init", elf_image(0x4000_1000)),
        ("/bin/hello", elf_image(0x4100_0000)),
    ]);
    let mut backend = InitramfsBackend::new(&archive);
    let mut system = System::boot();

    let space = system.table.alloc_address_space_id();
    let fds_id = system.table.alloc_fd_table_id();
    system.attach_init(space, fds_id).expect("attach init");

    assert_eq!(system.init_exit_status(), None);
    assert!(backend.loads.is_empty());

    let mut fds = MockFds {
        cloexec: 3,
        calls: 0,
    };
    let report = system
        .start_init("/init", &["init"], &[], &mut backend, Some(&mut fds))
        .expect("start /init");

    assert_eq!(report.image.entry, 0x4000_1000);
    assert_eq!(report.closed_fds, 3);
    assert_eq!(report.wake_vfork, None);
    assert_eq!(
        backend.loads,
        vec![("/init".to_string(), vec!["init".to_string()])]
    );
    assert_eq!(fds.calls, 1);

    let init = system.table.get(PID_INIT).expect("init");
    assert_eq!(
        init.address_space_id, space,
        "execve keeps the process' address space"
    );
    assert_eq!(init.fd_table_owner, fds_id);
    assert_eq!(init.state, State::Ready);
    assert_eq!(init.stack, USER_STACK_TOP);
    assert_eq!(init.tls, 0);
    assert_eq!(init.robust_list, 0);
    assert_eq!(init.pid, PID_INIT);

    // Only /init is on the run queue; the idle task is the fallback.
    assert_eq!(system.sched.runnable(), vec![PID_INIT]);
    assert!(!system.sched.is_runnable(PID_IDLE));

    // The first dispatch enters /init and marks it Running.
    let mut rec = Recorder::default();
    assert_eq!(system.schedule(&mut rec), Some(PID_INIT));
    assert_eq!(rec.seen, vec![PID_INIT]);
    assert_eq!(
        system.table.get(PID_INIT).expect("init").state,
        State::Running
    );
}

#[test]
fn a_missing_init_aborts_the_boot_without_touching_pid1() {
    let archive = initramfs(&[("/bin/hello", elf_image(0x4100_0000))]);
    let mut backend = InitramfsBackend::new(&archive);
    let mut system = System::boot();
    let space = system.table.alloc_address_space_id();
    let fds_id = system.table.alloc_fd_table_id();
    system.attach_init(space, fds_id).expect("attach init");

    let mut fds = MockFds {
        cloexec: 5,
        calls: 0,
    };
    assert_eq!(
        system.start_init("/init", &["init"], &[], &mut backend, Some(&mut fds)),
        Err(Errno::NoEnt)
    );
    assert_eq!(
        fds.calls, 0,
        "a failed execve must not close CLOEXEC descriptors"
    );

    let init = system.table.get(PID_INIT).expect("init");
    assert_eq!(init.state, State::Ready);
    assert_eq!(init.address_space_id, space);
    assert_eq!(init.fd_table_owner, fds_id);
    assert_eq!(init.stack, 0, "no image was loaded");
    assert_eq!(init.tls, 0);
    assert_eq!(init.robust_list, 0);
    assert_eq!(init.pending_signals, 0);
    assert_eq!(system.sched.runnable(), vec![PID_INIT]);
    assert_eq!(system.init_exit_status(), None);
}

#[test]
fn a_broken_image_is_rejected_and_the_old_image_survives() {
    let archive = initramfs(&[
        ("/init", elf_image(0x4000_1000)),
        ("/bin/broken", b"this is not an ELF file".to_vec()),
        ("/bin/no-entry", elf_image(0)),
    ]);
    let mut backend = InitramfsBackend::new(&archive);
    let mut system = System::boot();
    let space = system.table.alloc_address_space_id();
    let fds_id = system.table.alloc_fd_table_id();
    system.attach_init(space, fds_id).expect("attach init");
    system
        .start_init("/init", &["init"], &[], &mut backend, None)
        .expect("start /init");

    // The old image is the one /init was started with.
    let before = system.table.get(PID_INIT).expect("init").clone();

    assert_eq!(
        system.exec(
            PID_INIT,
            "/bin/broken",
            &["broken"],
            &[],
            &mut backend,
            None
        ),
        Err(Errno::NoExec),
        "a file without ELF magic is not an executable"
    );
    assert_eq!(
        system.exec(
            PID_INIT,
            "/bin/no-entry",
            &["no-entry"],
            &[],
            &mut backend,
            None
        ),
        Err(Errno::NoExec),
        "an image without an entry point must not be jumped to"
    );
    assert_eq!(
        system.exec(
            PID_INIT,
            "/bin/absent",
            &["absent"],
            &[],
            &mut backend,
            None
        ),
        Err(Errno::NoEnt),
        "a missing file is ENOENT"
    );

    let after = system.table.get(PID_INIT).expect("init");
    assert_eq!(after.stack, before.stack);
    assert_eq!(after.address_space_id, space);
    assert_eq!(after.fd_table_owner, fds_id);
    assert_eq!(after.state, State::Ready);
    assert_eq!(after.robust_list, before.robust_list);
}

#[test]
fn init_forks_and_execs_a_userland_program_from_the_initramfs() {
    let archive = initramfs(&[
        ("/init", elf_image(0x4000_1000)),
        ("/bin/hello", elf_image(0x4100_0000)),
    ]);
    let mut backend = InitramfsBackend::new(&archive);
    let mut system = System::boot();
    let init_space = system.table.alloc_address_space_id();
    let init_fds = system.table.alloc_fd_table_id();
    system
        .attach_init(init_space, init_fds)
        .expect("attach init");
    system
        .start_init("/init", &["init"], &[], &mut backend, None)
        .expect("start /init");

    // /init runs…
    let mut rec = Recorder::default();
    assert_eq!(system.schedule(&mut rec), Some(PID_INIT));

    // …and forks an app (no CLONE_VM: the app gets a private address space).
    let child = system.fork(PID_INIT, CHLD, 0, 0).expect("fork");
    let child_space = system.table.get(child).expect("child").address_space_id;
    assert_ne!(child_space, init_space, "apps get their own address space");
    assert_ne!(
        system.table.get(child).expect("child").fd_table_owner,
        init_fds,
        "apps get their own descriptor table"
    );

    // /init waits for the app (without WNOHANG the caller blocks).
    assert_eq!(
        system.wait4(PID_INIT, child as i32, 0),
        Ok(WaitResult::WouldBlock)
    );
    assert_eq!(
        system.table.get(PID_INIT).expect("init").state,
        State::Blocked
    );

    // The app runs, execs /bin/hello and exits with 42.
    assert_eq!(system.schedule(&mut rec), Some(child));
    system
        .exec(child, "/bin/hello", &["hello"], &[], &mut backend, None)
        .expect("exec app");
    assert_eq!(
        system.table.get(child).expect("child").address_space_id,
        child_space,
        "execve loads into the existing process, it does not change the space"
    );
    assert_eq!(
        system.table.get(child).expect("child").stack,
        USER_STACK_TOP
    );
    assert!(backend.loads.iter().any(|(path, _)| path == "/bin/hello"));
    system.exit(child, 42).expect("app exits");

    assert!(sigchld_pending(&system.table, PID_INIT));
    assert_eq!(
        system.table.get(PID_INIT).expect("init").state,
        State::Ready,
        "the waiting parent is woken by the child exit"
    );

    // wait4 reaps the zombie and reports the exit status.
    match system
        .wait4(PID_INIT, child as i32, WNOHANG)
        .expect("wait4")
    {
        WaitResult::Reaped { pid, status } => {
            assert_eq!(pid, child);
            assert!(wifexited(status));
            assert_eq!(wexitstatus(status), 42);
            assert!(!wifsignaled(status));
        }
        other => panic!("expected Reaped, got {other:?}"),
    }
    assert!(
        system.table.get(child).is_none(),
        "the zombie is gone after reaping"
    );
    assert!(!system.table.children_of(PID_INIT).contains(&child));
    assert_eq!(system.reap(), vec![], "nothing left to reap");
}

#[test]
fn a_signal_killed_app_reports_wifsignaled_and_is_reaped() {
    let archive = initramfs(&[("/init", elf_image(0x4000_1000))]);
    let mut backend = InitramfsBackend::new(&archive);
    let mut system = System::boot();
    let space = system.table.alloc_address_space_id();
    let fds_id = system.table.alloc_fd_table_id();
    system.attach_init(space, fds_id).expect("attach init");
    system
        .start_init("/init", &["init"], &[], &mut backend, None)
        .expect("start /init");

    let child = system.fork(PID_INIT, CHLD, 0, 0).expect("fork");
    system.kill(child, Signal::SigKill).expect("kill");

    match system
        .wait4(PID_INIT, child as i32, WNOHANG)
        .expect("wait4")
    {
        WaitResult::Reaped { pid, status } => {
            assert_eq!(pid, child);
            assert!(wifsignaled(status));
            assert_eq!(wtermsig(status), 9);
            assert!(!wifexited(status));
        }
        other => panic!("expected Reaped, got {other:?}"),
    }
}

#[test]
fn children_of_init_get_private_resources() {
    let mut system = boot_with_init(100, 200);

    let first = system.fork(PID_INIT, CHLD, 0, 0).expect("first child");
    let second = system.fork(PID_INIT, CHLD, 0, 0).expect("second child");
    let shared = system
        .fork(PID_INIT, CHLD | CLONE_VM, 0, 0)
        .expect("shared child");

    let init = system.table.get(PID_INIT).expect("init").clone();
    let first_proc = system.table.get(first).expect("first");
    let second_proc = system.table.get(second).expect("second");
    let shared_proc = system.table.get(shared).expect("shared");

    assert_ne!(first_proc.address_space_id, init.address_space_id);
    assert_ne!(second_proc.address_space_id, init.address_space_id);
    assert_ne!(
        first_proc.address_space_id, second_proc.address_space_id,
        "each process gets its own page-table identity"
    );
    assert_ne!(first_proc.fd_table_owner, init.fd_table_owner);
    assert_ne!(first_proc.fd_table_owner, second_proc.fd_table_owner);

    assert_eq!(
        shared_proc.address_space_id, init.address_space_id,
        "CLONE_VM shares the address space"
    );
    assert_ne!(
        shared_proc.fd_table_owner, init.fd_table_owner,
        "CLONE_VM does not share the descriptor table"
    );
}

#[test]
fn init_death_hands_its_children_to_idle_and_stops_the_run_queue() {
    let mut system = boot_with_init(100, 200);
    let desktop = system.fork(PID_INIT, CHLD, 0, 0).expect("desktop");
    let mut rec = Recorder::default();
    assert_eq!(system.schedule(&mut rec), Some(PID_INIT));

    let report = system.exit(PID_INIT, 0).expect("/init exits");
    assert_eq!(report.reparented, vec![desktop]);
    assert_eq!(
        system.table.get(desktop).expect("desktop").ppid,
        PID_IDLE,
        "the desktop survives as a child of the idle task"
    );
    assert_eq!(
        system.init_exit_status(),
        Some(0),
        "the kernel notices that /init is gone"
    );

    // The desktop is still runnable; the kernel decides what to do with it.
    assert!(system.sched.is_runnable(desktop));
    assert!(system.table.get(PID_INIT).expect("init").is_zombie());
    // Reaping the init zombie is the kernel supervisor's choice.
    system.reap();
    assert!(system.table.get(PID_INIT).is_none());
}

#[test]
fn init_exit_status_reports_the_wait_status() {
    let mut system = System::boot();
    assert_eq!(system.init_exit_status(), None);
    system.exit(PID_INIT, 3).expect("init exits");
    assert_eq!(system.init_exit_status(), Some(3 << 8));

    let mut killed = System::boot();
    killed.kill(PID_INIT, Signal::SigKill).expect("kill init");
    let status = killed.init_exit_status().expect("init died");
    assert!(wifsignaled(status));
    assert_eq!(wtermsig(status), 9);
}

#[test]
fn start_init_requeues_a_forgotten_init() {
    let archive = initramfs(&[("/init", elf_image(0x4000_1000))]);
    let mut backend = InitramfsBackend::new(&archive);
    let mut system = System::boot();
    system.sched.remove(PID_INIT);
    assert!(!system.sched.is_runnable(PID_INIT));

    system
        .start_init("/init", &["init"], &[], &mut backend, None)
        .expect("start /init");
    assert!(system.sched.is_runnable(PID_INIT));
}

#[test]
fn attach_init_rejects_a_dead_init() {
    let mut system = System::boot();
    system.exit(PID_INIT, 0).expect("init exits");
    assert_eq!(
        system.attach_init(1, 1),
        Err(Errno::Srch),
        "a zombie cannot be given a fresh address space"
    );
}
