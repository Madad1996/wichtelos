//! Linux AArch64 syscall numbers, errno values and calling conventions.
//!
//! The Linux ABI on arm64 passes the syscall number in `x8`, the arguments in
//! `x0..x5`, and returns the result in `x0`. Errors are returned as negative
//! `-errno` values; [`SyscallResult`] models that without allocating.

/// Syscall numbers used by rkos (subset of `include/uapi/asm-generic/unistd.h`).
#[allow(non_camel_case_types)]
pub struct NR;

#[allow(non_upper_case_globals)]
impl NR {
    pub const io_setup: u64 = 0;
    pub const io_destroy: u64 = 1;
    pub const io_submit: u64 = 2;
    pub const io_cancel: u64 = 3;
    pub const io_getevents: u64 = 4;
    pub const setxattr: u64 = 5;
    pub const lsetxattr: u64 = 6;
    pub const fsetxattr: u64 = 7;
    pub const getxattr: u64 = 8;
    pub const lgetxattr: u64 = 9;
    pub const fgetxattr: u64 = 10;
    pub const listxattr: u64 = 11;
    pub const llistxattr: u64 = 12;
    pub const flistxattr: u64 = 13;
    pub const removexattr: u64 = 14;
    pub const lremovexattr: u64 = 15;
    pub const fremovexattr: u64 = 16;
    pub const getcwd: u64 = 17;
    pub const lookup_dcookie: u64 = 18;
    pub const eventfd2: u64 = 19;
    pub const epoll_create1: u64 = 20;
    pub const epoll_ctl: u64 = 21;
    pub const epoll_pwait: u64 = 22;
    pub const dup: u64 = 23;
    pub const dup3: u64 = 24;
    pub const fcntl: u64 = 25;
    pub const inotify_init1: u64 = 26;
    pub const inotify_add_watch: u64 = 27;
    pub const inotify_rm_watch: u64 = 28;
    pub const ioctl: u64 = 29;
    pub const ioprio_set: u64 = 30;
    pub const ioprio_get: u64 = 31;
    pub const flock: u64 = 32;
    pub const mknodat: u64 = 33;
    pub const mkdirat: u64 = 34;
    pub const unlinkat: u64 = 35;
    pub const symlinkat: u64 = 36;
    pub const linkat: u64 = 37;
    pub const renameat: u64 = 38;
    pub const umount2: u64 = 39;
    pub const mount: u64 = 40;
    pub const pivot_root: u64 = 41;
    pub const nfsservctl: u64 = 42;
    pub const statfs: u64 = 43;
    pub const fstatfs: u64 = 44;
    pub const truncate: u64 = 45;
    pub const ftruncate: u64 = 46;
    pub const fallocate: u64 = 47;
    pub const faccessat: u64 = 48;
    pub const chdir: u64 = 49;
    pub const fchdir: u64 = 50;
    pub const chroot: u64 = 51;
    pub const fchmod: u64 = 52;
    pub const fchmodat: u64 = 53;
    pub const fchownat: u64 = 54;
    pub const fchown: u64 = 55;
    pub const openat: u64 = 56;
    pub const close: u64 = 57;
    pub const vhangup: u64 = 58;
    pub const pipe2: u64 = 59;
    pub const quotactl: u64 = 60;
    pub const getdents64: u64 = 61;
    pub const lseek: u64 = 62;
    pub const read: u64 = 63;
    pub const write: u64 = 64;
    pub const readv: u64 = 65;
    pub const writev: u64 = 66;
    pub const pread64: u64 = 67;
    pub const pwrite64: u64 = 68;
    pub const preadv: u64 = 69;
    pub const pwritev: u64 = 70;
    pub const sendfile: u64 = 71;
    pub const pselect6: u64 = 72;
    pub const ppoll: u64 = 73;
    pub const signalfd4: u64 = 74;
    pub const vmsplice: u64 = 75;
    pub const splice: u64 = 76;
    pub const tee: u64 = 77;
    pub const readlinkat: u64 = 78;
    pub const newfstatat: u64 = 79;
    pub const fstat: u64 = 80;
    pub const sync: u64 = 81;
    pub const fsync: u64 = 82;
    pub const fdatasync: u64 = 83;
    pub const sync_file_range: u64 = 84;
    pub const timerfd_create: u64 = 85;
    pub const timerfd_settime: u64 = 86;
    pub const timerfd_gettime: u64 = 87;
    pub const utimensat: u64 = 88;
    pub const acct: u64 = 89;
    pub const capget: u64 = 90;
    pub const capset: u64 = 91;
    pub const personality: u64 = 92;
    pub const exit: u64 = 93;
    pub const exit_group: u64 = 94;
    pub const waitid: u64 = 95;
    pub const set_tid_address: u64 = 96;
    pub const unshare: u64 = 97;
    pub const futex: u64 = 98;
    pub const set_robust_list: u64 = 99;
    pub const get_robust_list: u64 = 100;
    pub const nanosleep: u64 = 101;
    pub const getitimer: u64 = 102;
    pub const setitimer: u64 = 103;
    pub const kexec_load: u64 = 104;
    pub const init_module: u64 = 105;
    pub const delete_module: u64 = 106;
    pub const timer_create: u64 = 107;
    pub const timer_gettime: u64 = 108;
    pub const timer_getoverrun: u64 = 109;
    pub const timer_settime: u64 = 110;
    pub const timer_delete: u64 = 111;
    pub const clock_settime: u64 = 112;
    pub const clock_gettime: u64 = 113;
    pub const clock_getres: u64 = 114;
    pub const clock_nanosleep: u64 = 115;
    pub const syslog: u64 = 116;
    pub const ptrace: u64 = 117;
    pub const sched_setparam: u64 = 118;
    pub const sched_setscheduler: u64 = 119;
    pub const sched_getscheduler: u64 = 120;
    pub const sched_getparam: u64 = 121;
    pub const sched_setaffinity: u64 = 122;
    pub const sched_getaffinity: u64 = 123;
    pub const sched_yield: u64 = 124;
    pub const sched_get_priority_max: u64 = 125;
    pub const sched_get_priority_min: u64 = 126;
    pub const sched_rr_get_interval: u64 = 127;
    pub const restart_syscall: u64 = 128;
    pub const kill: u64 = 129;
    pub const tkill: u64 = 130;
    pub const tgkill: u64 = 131;
    pub const sigaltstack: u64 = 132;
    pub const rt_sigsuspend: u64 = 133;
    pub const rt_sigaction: u64 = 134;
    pub const rt_sigprocmask: u64 = 135;
    pub const rt_sigpending: u64 = 136;
    pub const rt_sigtimedwait: u64 = 137;
    pub const rt_sigqueueinfo: u64 = 138;
    pub const rt_sigreturn: u64 = 139;
    pub const setpriority: u64 = 140;
    pub const getpriority: u64 = 141;
    pub const reboot: u64 = 142;
    pub const setregid: u64 = 143;
    pub const setgid: u64 = 144;
    pub const setreuid: u64 = 145;
    pub const setuid: u64 = 146;
    pub const setresuid: u64 = 147;
    pub const getresuid: u64 = 148;
    pub const setresgid: u64 = 149;
    pub const getresgid: u64 = 150;
    pub const setfsuid: u64 = 151;
    pub const setfsgid: u64 = 152;
    pub const times: u64 = 153;
    pub const setpgid: u64 = 154;
    pub const getpgid: u64 = 155;
    pub const getsid: u64 = 156;
    pub const setsid: u64 = 157;
    pub const getgroups: u64 = 158;
    pub const setgroups: u64 = 159;
    pub const uname: u64 = 160;
    pub const sethostname: u64 = 161;
    pub const setdomainname: u64 = 162;
    pub const getrlimit: u64 = 163;
    pub const setrlimit: u64 = 164;
    pub const getrusage: u64 = 165;
    pub const umask: u64 = 166;
    pub const prctl: u64 = 167;
    pub const getcpu: u64 = 168;
    pub const gettimeofday: u64 = 169;
    pub const settimeofday: u64 = 170;
    pub const adjtimex: u64 = 171;
    pub const getpid: u64 = 172;
    pub const getppid: u64 = 173;
    pub const getuid: u64 = 174;
    pub const geteuid: u64 = 175;
    pub const getgid: u64 = 176;
    pub const getegid: u64 = 177;
    pub const gettid: u64 = 178;
    pub const sysinfo: u64 = 179;
    pub const mq_open: u64 = 180;
    pub const mq_unlink: u64 = 181;
    pub const mq_timedsend: u64 = 182;
    pub const mq_timedreceive: u64 = 183;
    pub const mq_notify: u64 = 184;
    pub const mq_getsetattr: u64 = 185;
    pub const msgget: u64 = 186;
    pub const msgctl: u64 = 187;
    pub const msgrcv: u64 = 188;
    pub const msgsnd: u64 = 189;
    pub const semget: u64 = 190;
    pub const semctl: u64 = 191;
    pub const semtimedop: u64 = 192;
    pub const semop: u64 = 193;
    pub const shmget: u64 = 194;
    pub const shmctl: u64 = 195;
    pub const shmat: u64 = 196;
    pub const shmdt: u64 = 197;
    pub const socket: u64 = 198;
    pub const socketpair: u64 = 199;
    pub const bind: u64 = 200;
    pub const listen: u64 = 201;
    pub const accept: u64 = 202;
    pub const connect: u64 = 203;
    pub const getsockname: u64 = 204;
    pub const getpeername: u64 = 205;
    pub const sendto: u64 = 206;
    pub const recvfrom: u64 = 207;
    pub const setsockopt: u64 = 208;
    pub const getsockopt: u64 = 209;
    pub const shutdown: u64 = 210;
    pub const sendmsg: u64 = 211;
    pub const recvmsg: u64 = 212;
    pub const readahead: u64 = 213;
    pub const brk: u64 = 214;
    pub const munmap: u64 = 215;
    pub const mremap: u64 = 216;
    pub const add_key: u64 = 217;
    pub const request_key: u64 = 218;
    pub const keyctl: u64 = 219;
    pub const clone: u64 = 220;
    pub const execve: u64 = 221;
    pub const mmap: u64 = 222;
    pub const fadvise64: u64 = 223;
    pub const swapon: u64 = 224;
    pub const swapoff: u64 = 225;
    pub const mprotect: u64 = 226;
    pub const msync: u64 = 227;
    pub const mlock: u64 = 228;
    pub const munlock: u64 = 229;
    pub const mlockall: u64 = 230;
    pub const munlockall: u64 = 231;
    pub const mincore: u64 = 232;
    pub const madvise: u64 = 233;
    pub const remap_file_pages: u64 = 234;
    pub const mbind: u64 = 235;
    pub const get_mempolicy: u64 = 236;
    pub const set_mempolicy: u64 = 237;
    pub const migrate_pages: u64 = 238;
    pub const move_pages: u64 = 239;
    pub const rt_tgsigqueueinfo: u64 = 240;
    pub const perf_event_open: u64 = 241;
    pub const accept4: u64 = 242;
    pub const recvmmsg: u64 = 243;
    pub const arch_specific_syscall: u64 = 244;
    pub const wait4: u64 = 260;
    pub const prlimit64: u64 = 261;
    pub const fanotify_init: u64 = 262;
    pub const fanotify_mark: u64 = 263;
    pub const name_to_handle_at: u64 = 264;
    pub const open_by_handle_at: u64 = 265;
    pub const clock_adjtime: u64 = 266;
    pub const syncfs: u64 = 267;
    pub const setns: u64 = 268;
    pub const sendmmsg: u64 = 269;
    pub const process_vm_readv: u64 = 270;
    pub const process_vm_writev: u64 = 271;
    pub const kcmp: u64 = 272;
    pub const finit_module: u64 = 273;
    pub const sched_setattr: u64 = 274;
    pub const sched_getattr: u64 = 275;
    pub const renameat2: u64 = 276;
    pub const seccomp: u64 = 277;
    pub const getrandom: u64 = 278;
    pub const memfd_create: u64 = 279;
    pub const bpf: u64 = 280;
    pub const execveat: u64 = 281;
    pub const userfaultfd: u64 = 282;
    pub const membarrier: u64 = 283;
    pub const mlock2: u64 = 284;
    pub const copy_file_range: u64 = 285;
    pub const preadv2: u64 = 286;
    pub const pwritev2: u64 = 287;
    pub const pkey_mprotect: u64 = 288;
    pub const pkey_alloc: u64 = 289;
    pub const pkey_free: u64 = 290;
    pub const statx: u64 = 291;
    pub const io_pgetevents: u64 = 292;
    pub const rseq: u64 = 293;
    pub const kexec_file_load: u64 = 294;
    pub const pidfd_send_signal: u64 = 424;
    pub const io_uring_setup: u64 = 425;
    pub const io_uring_enter: u64 = 426;
    pub const io_uring_register: u64 = 427;
    pub const open_tree: u64 = 428;
    pub const move_mount: u64 = 429;
    pub const fsopen: u64 = 430;
    pub const fsconfig: u64 = 431;
    pub const fsmount: u64 = 432;
    pub const fspick: u64 = 433;
    pub const pidfd_open: u64 = 434;
    pub const clone3: u64 = 435;
    pub const close_range: u64 = 436;
    pub const openat2: u64 = 437;
    pub const pidfd_getfd: u64 = 438;
    pub const faccessat2: u64 = 439;
    pub const process_madvise: u64 = 440;
    /// rkos extension (not a Linux number): ICMP echo via the kernel stack.
    /// `a0` = packed IPv4 address, `a1` = timeout in ms; returns RTT in ms.
    pub const rkos_net_ping: u64 = 1000;
}

/// Linux errno values (subset).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum Errno {
    Perm = 1,
    NoEnt = 2,
    Srch = 3,
    Intr = 4,
    Io = 5,
    Nxio = 6,
    TooBig = 7,
    NoExec = 8,
    BadF = 9,
    Child = 10,
    Again = 11,
    NoMem = 12,
    Access = 13,
    Fault = 14,
    Busy = 16,
    Exists = 17,
    Xdev = 18,
    NoDev = 19,
    NotDir = 20,
    IsDir = 21,
    Inval = 22,
    NFile = 23,
    MFile = 24,
    NotTy = 25,
    Fbig = 27,
    NoSpc = 28,
    SPipe = 29,
    Rofs = 30,
    MLink = 31,
    Pipe = 32,
    Range = 34,
    NoSys = 38,
    NoMsg = 42,
    FSync = 75,
    NoData = 61,
    Time = 62,
    NoProtoOpt = 92,
    TooManyLinks = 40,
    MsgSize = 90,
    NotSupp = 95,
    NotSock = 88,
    ProtoNoSupport = 93,
    AddrNotAvail = 99,
    NetUnreach = 101,
    ConnReset = 104,
    Timer = 110,
    InProgress = 115,
    Already = 114,
    Canceled = 125,
    Ownerdied = 130,
    NotRecoverable = 131,
}

impl Errno {
    pub const fn neg(self) -> i64 {
        -(self as i32) as i64
    }
}

/// The six arguments of a syscall.
#[derive(Clone, Copy, Debug, Default)]
pub struct SyscallArgs {
    pub a0: u64,
    pub a1: u64,
    pub a2: u64,
    pub a3: u64,
    pub a4: u64,
    pub a5: u64,
}

impl SyscallArgs {
    pub const fn new(a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> Self {
        Self {
            a0,
            a1,
            a2,
            a3,
            a4,
            a5,
        }
    }
}

/// Decoded syscall call: number + arguments.
#[derive(Clone, Copy, Debug)]
pub struct Syscall {
    pub number: u64,
    pub args: SyscallArgs,
}

/// Result of a syscall: `Ok(value)` or `Err(errno)`.
pub type SyscallResult = Result<u64, Errno>;
