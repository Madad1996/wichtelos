//! Process syscalls: `clone`, `execve`, `wait4`.

mod common;

use common::*;
use rkos_linux_abi::{Errno, NR};

const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
const SIGCHLD_FLAG: u64 = 17;

#[test]
fn clone_delegates_and_writes_the_parent_tid() {
    let mut h = Harness::new();
    let ptid = h.user_buf(4);
    let flags = SIGCHLD_FLAG | CLONE_PARENT_SETTID;
    assert_eq!(
        h.call(NR::clone, [flags, 0, ptid, 0, 0, 0]),
        Ok(CHILD_PID as u64)
    );
    assert_eq!(h.proc.fork_calls, vec![(flags, 0, 0)]);
    assert_eq!(read_u32(&h.get(ptid, 4), 0), CHILD_PID);
}

#[test]
fn clone_passes_stack_and_tls() {
    let mut h = Harness::new();
    assert_eq!(
        h.call(NR::clone, [SIGCHLD_FLAG, 0x7000_0000, 0, 0x1234, 0, 0]),
        Ok(CHILD_PID as u64)
    );
    assert_eq!(h.proc.fork_calls, vec![(SIGCHLD_FLAG, 0x7000_0000, 0x1234)]);
}

#[test]
fn execve_copies_path_argv_and_envp() {
    let mut h = Harness::new();
    let path = h.put_str("/bin/app");
    let arg0 = h.put_str("app");
    let arg1 = h.put_str("--flag");
    let env = h.put_str("LANG=C");
    let argv = put_u64s(&mut h, &[arg0, arg1, 0]);
    let envp = put_u64s(&mut h, &[env, 0]);

    assert_eq!(h.call(NR::execve, [path, argv, envp, 0, 0, 0]), Ok(0));
    assert_eq!(
        h.proc.exec_calls,
        vec![(
            "/bin/app".to_string(),
            vec!["app".to_string(), "--flag".to_string()],
            vec!["LANG=C".to_string()]
        )]
    );
}

#[test]
fn execve_reports_bad_paths_before_touching_the_process() {
    let mut h = Harness::new();
    assert_eq!(h.call(NR::execve, [0, 0, 0, 0, 0, 0]), Err(Errno::Fault));
    let empty = h.put_str("");
    assert_eq!(
        h.call(NR::execve, [empty, 0, 0, 0, 0, 0]),
        Err(Errno::NoEnt)
    );
    let path = h.put_str("/bin/app");
    assert_eq!(
        h.call(NR::execve, [path, u64::MAX, 0, 0, 0, 0]),
        Err(Errno::Fault)
    );
    assert!(h.proc.exec_calls.is_empty());
}

#[test]
fn wait4_reaps_a_child_and_writes_status_and_rusage() {
    let mut h = Harness::new();
    h.proc.wait_result = Some((CHILD_PID, 0x100));
    let status = h.user_buf(4);
    let rusage = h.user_buf(144);

    assert_eq!(
        h.call(NR::wait4, [CHILD_PID as u64, status, 0, rusage, 0, 0]),
        Ok(CHILD_PID as u64)
    );
    assert_eq!(h.proc.wait_calls, vec![(CHILD_PID as i32, 0)]);
    assert_eq!(read_u32(&h.get(status, 4), 0), 0x100);
    assert_eq!(h.get(rusage, 144), vec![0u8; 144]);
}

#[test]
fn wait4_wnohang_with_nothing_to_reap_returns_zero() {
    let mut h = Harness::new();
    assert_eq!(h.call(NR::wait4, [u64::MAX, 0, 1, 0, 0, 0]), Ok(0));
    assert_eq!(h.proc.wait_calls, vec![(-1, 1)]);
}

#[test]
fn wait4_bad_status_pointer_is_a_fault() {
    let mut h = Harness::new();
    h.proc.wait_result = Some((CHILD_PID, 0));
    assert_eq!(
        h.call(NR::wait4, [CHILD_PID as u64, u64::MAX, 0, 0, 0, 0]),
        Err(Errno::Fault)
    );
}
