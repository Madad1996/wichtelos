//! Interfaces between the syscall table, the VFS and the process layer.
#![allow(dead_code)]

use crate::abi::Errno;

/// Physical memory window exposed by a device (e.g. `/dev/fb0`).
///
/// The syscall/runner layer maps `len` bytes starting at `phys` into the
/// process' address space. The VFS only describes the window; it never touches
/// the device memory itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MmapInfo {
    /// Physical base address of the window.
    pub phys: u64,
    /// Length of the window in bytes.
    pub len: u64,
}

/// An open file description.
pub trait File {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Errno>;
    fn write(&mut self, buf: &[u8]) -> Result<usize, Errno>;
    fn seek(&mut self, offset: i64, whence: u32) -> Result<u64, Errno>;
    fn is_tty(&self) -> bool {
        false
    }
    fn stat(&self) -> FileStat;

    /// Physical window for `mmap`-able devices.
    ///
    /// Regular files and most devices return `None`; `/dev/fb0` returns its
    /// framebuffer. The returned address is physical (the runner maps it), not
    /// a kernel virtual address.
    fn mmap_info(&self) -> Option<MmapInfo> {
        None
    }

    /// Readiness for `poll(2)`/`select(2)`.
    ///
    /// Returns the subset of `events` that is currently ready. Regular files
    /// and the console are ready for the operations they support, so the
    /// default reports the requested read/write bits. Devices with queues
    /// (`/dev/input0`) and pipes override this.
    fn poll(&mut self, events: u16) -> Result<u16, Errno> {
        Ok(events & (crate::poll::POLLIN | crate::poll::POLLOUT))
    }
}

/// Metadata returned by `fstat`/`newfstatat`.
#[derive(Clone, Copy, Debug, Default)]
pub struct FileStat {
    pub size: u64,
    pub mode: u32,
    pub ino: u64,
    pub nlink: u32,
    pub is_dir: bool,
}

/// The process' file descriptor table.
///
/// The table is the only object the syscall layer needs for `openat`,
/// `close`, `read`, `write`, `lseek`, `dup`/`dup2`, `getdents64`, `ioctl` and
/// `pipe2`. The last three have default implementations so existing tables
/// stay valid; a table that does not support them reports `ENOTTY`/`ENOSYS`.
/// Platform hook for AF_INET sockets.
///
/// Implemented by the kernel over `rkos-net`; the VFS owns the descriptors and
/// forwards `socket`/`connect`/`read`/`write`/`poll` for internet sockets here.
/// Identifiers are opaque and only meaningful to the backend.
pub trait NetSockets {
    fn socket(&self, type_: i32, protocol: i32) -> Result<u64, Errno>;
    fn connect(&self, id: u64, addr: [u8; 4], port: u16) -> Result<(), Errno>;
    fn send(&self, id: u64, data: &[u8]) -> Result<usize, Errno>;
    fn recv(&self, id: u64, out: &mut [u8]) -> Result<usize, Errno>;
    fn close(&self, id: u64);
    fn shutdown(&self, id: u64, how: i32) -> Result<(), Errno>;
    /// Readiness for `poll(2)` (`events`/return use the POLL* bits).
    fn poll(&self, id: u64, events: u16) -> u16;
}

pub trait FileTable {
    fn open(&mut self, path: &str, flags: u32, mode: u32) -> Result<i32, Errno>;
    fn close(&mut self, fd: i32) -> Result<(), Errno>;
    fn fd(&mut self, fd: i32) -> Result<&mut dyn File, Errno>;
    fn dup(&mut self, fd: i32) -> Result<i32, Errno>;
    fn dup2(&mut self, old: i32, new: i32) -> Result<i32, Errno>;

    /// `getdents64(fd, out)`: fill `out` with `linux_dirent64` records for an
    /// open directory descriptor.
    ///
    /// The table owns the directory cursor; a call returns the next records,
    /// `Ok(0)` at end of directory, or `EINVAL` when `out` cannot hold even
    /// one record. Tables without directory support return `ENOTTY`.
    fn readdir(&mut self, _fd: i32, _out: &mut [u8]) -> Result<usize, Errno> {
        Err(Errno::NotTy)
    }

    /// `ioctl(fd, request, arg)`.
    ///
    /// `arg` is the **kernel virtual address** of the request argument buffer,
    /// not a user pointer: the syscall layer must validate/copy the userspace
    /// buffer first (via [`crate::UserMemory`]) and pass that address. The
    /// buffer size is request specific (36 bytes for `TCGETS`/`TCSETS`,
    /// 8 bytes for `TIOCGWINSZ`/`TIOCSWINSZ`). Returns the ioctl result value
    /// (usually zero) or `ENOTTY` for unsupported requests.
    fn ioctl(&mut self, _fd: i32, _request: u64, _arg: u64) -> Result<u64, Errno> {
        Err(Errno::NotTy)
    }

    /// `mmap(fd, offset)`: physical window of a device descriptor.
    ///
    /// Returns [`Errno::NotSupp`] for non-mappable files. The runner maps the
    /// pages; this method only validates the descriptor/offset and returns the
    /// window description. Tables without mmap support keep the default.
    fn mmap(&mut self, _fd: i32, _offset: u64) -> Result<MmapInfo, Errno> {
        Err(Errno::NotSupp)
    }

    /// `memfd_create(name, flags)`: anonymous, mappable shared-memory file.
    ///
    /// The returned descriptor supports `read`/`write`/`ftruncate`/`mmap`
    /// ([`crate::FileTable::mmap`]). `flags` is a subset of
    /// `MFD_CLOEXEC`/`MFD_ALLOW_SEALING`. Tables without memfd support return
    /// `ENOSYS`.
    fn memfd_create(&mut self, _name: &str, _flags: u32) -> Result<i32, Errno> {
        Err(Errno::NoSys)
    }

    /// `ftruncate(fd, len)`: resize a file/memfd.
    fn ftruncate(&mut self, _fd: i32, _len: u64) -> Result<(), Errno> {
        Err(Errno::NoSys)
    }

    /// `socket(domain, type, protocol)` - `AF_UNIX` only in rkos.
    fn socket(&mut self, _domain: i32, _type: i32, _protocol: i32) -> Result<i32, Errno> {
        Err(Errno::NoSys)
    }

    /// `socket(AF_INET, ...)`: descriptor backed by [`NetSockets`].
    fn socket_inet(&mut self, _type: i32, _protocol: i32) -> Result<i32, Errno> {
        Err(Errno::NoSys)
    }

    /// `connect(fd, sockaddr_in)` for an AF_INET descriptor.
    fn connect_inet(&mut self, _fd: i32, _addr: [u8; 4], _port: u16) -> Result<(), Errno> {
        Err(Errno::NoSys)
    }

    /// Whether `fd` is an AF_INET socket (the runner blocks reads on those).
    fn is_net_socket(&self, _fd: i32) -> bool {
        false
    }

    /// `socketpair(domain, type, protocol, fds)`.
    fn socketpair(
        &mut self,
        _domain: i32,
        _type: i32,
        _protocol: i32,
    ) -> Result<(i32, i32), Errno> {
        Err(Errno::NoSys)
    }

    /// `bind(fd, path)`: bind an `AF_UNIX` socket to a filesystem path.
    fn bind(&mut self, _fd: i32, _path: &str) -> Result<(), Errno> {
        Err(Errno::NoSys)
    }

    /// `listen(fd, backlog)`.
    fn listen(&mut self, _fd: i32, _backlog: i32) -> Result<(), Errno> {
        Err(Errno::NoSys)
    }

    /// `accept(fd)`: return a new connected descriptor.
    fn accept(&mut self, _fd: i32, _flags: i32) -> Result<i32, Errno> {
        Err(Errno::NoSys)
    }

    /// `connect(fd, path)`.
    fn connect(&mut self, _fd: i32, _path: &str) -> Result<(), Errno> {
        Err(Errno::NoSys)
    }

    /// `sendmsg(fd, data, fds, flags)` with optional `SCM_RIGHTS` fds.
    ///
    /// `data` is the concatenation of the user `iovec`s, `fds` are descriptor
    /// numbers **of this table**. The implementation queues the message on the
    /// peer; the fds must be duplicated into a form the receiving table can
    /// install (see [`FileTable::recvmsg`]). Returns the bytes sent.
    fn sendmsg(
        &mut self,
        _fd: i32,
        _data: &[u8],
        _fds: &[i32],
        _flags: u64,
    ) -> Result<usize, Errno> {
        Err(Errno::NoSys)
    }

    /// `recvmsg(fd, data, fds, flags)`.
    ///
    /// `fds` is the capacity the receiver offers for `SCM_RIGHTS`; the
    /// implementation installs at most that many descriptors in this table
    /// (close-on-exec per `MSG_CMSG_CLOEXEC`) and returns
    /// `(bytes, carried_fds)`. `carried_fds > fds.len()` tells the syscall
    /// layer to set `MSG_CTRUNC`; descriptors that do not fit are dropped.
    fn recvmsg(
        &mut self,
        _fd: i32,
        _data: &mut [u8],
        _fds: &mut [i32],
        _flags: u64,
    ) -> Result<(usize, usize), Errno> {
        Err(Errno::NoSys)
    }

    /// `pipe2(fds, 0)`: create a pipe and return `(read_fd, write_fd)`.
    ///
    /// Reads from an empty pipe with a live writer report `EAGAIN` (the table
    /// has no scheduler to block on), reads after the last writer closed
    /// return end-of-file, and writes with no reader report `EPIPE`. Tables
    /// without pipe support return `ENOSYS`.
    fn pipe(&mut self) -> Result<(i32, i32), Errno> {
        Err(Errno::NoSys)
    }

    /// `fsync(fd)`/`fdatasync(fd)`: flush the filesystem state of an open
    /// descriptor to its backing store.
    ///
    /// The table resolves `fd` and forwards to the file's filesystem; tables
    /// without a backing store may keep the default `ENOSYS`.
    fn fsync(&mut self, _fd: i32) -> Result<(), Errno> {
        Err(Errno::NoSys)
    }

    /// `mkdirat(dirfd, path, mode)` with `dirfd == AT_FDCWD`.
    ///
    /// The syscall layer has no per-directory lookup; the kernel resolves the
    /// path against the process cwd before dispatching. Tables without
    /// directory creation return `ENOSYS`.
    fn mkdir(&mut self, _path: &str, _mode: u32) -> Result<(), Errno> {
        Err(Errno::NoSys)
    }
}

/// Console/TTY used by stdin/stdout/stderr and `/dev/console`.
pub trait Console {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Errno>;
    fn write(&mut self, buf: &[u8]) -> Result<usize, Errno>;
}

/// Process management as seen by the syscall layer.
pub trait ProcessApi {
    fn pid(&self) -> u32;
    fn ppid(&self) -> u32;
    fn exit(&mut self, code: i32) -> !;
    fn exit_group(&mut self, code: i32) -> !;
    fn yield_now(&mut self);
    fn sleep_ms(&mut self, ms: u64);

    /// rkos extension: ICMP echo (`ping 10.0.2.2`) via the kernel network
    /// stack. `ip` is the destination, `timeout_ms` bounds the wait; returns
    /// the round-trip time in milliseconds. Platforms without a NIC return
    /// [`Errno::NoDev`], kernels without networking support [`Errno::NoSys`].
    fn net_ping(&mut self, _ip: [u8; 4], _timeout_ms: u64) -> Result<u64, Errno> {
        Err(Errno::NoSys)
    }

    /// `clone(2)` as used by `fork(2)` on aarch64.
    ///
    /// `flags` carries the `CLONE_*` bits **and** the exit signal in the low
    /// byte (`CSIGNAL`), `stack` is the child stack pointer (0 = inherit) and
    /// `tls` is installed when `CLONE_SETTLS` is set. Returns the child PID in
    /// the parent; the runner starts the child with `x0 = 0`.
    ///
    /// Tables without process support return `ENOSYS`.
    fn fork(&mut self, _flags: u64, _stack: u64, _tls: u64) -> Result<u32, Errno> {
        Err(Errno::NoSys)
    }

    /// `execve(2)`.
    ///
    /// On success the implementation has already replaced the process image
    /// (the old EL0 context must never resume); this method then returns
    /// `Ok(())` so the syscall layer can report success. Every error path must
    /// return the error **without** changing the image.
    fn execve(&mut self, _path: &str, _argv: &[&str], _envp: &[&str]) -> Result<(), Errno> {
        Err(Errno::NoSys)
    }

    /// Thread-group id (`getpid`): equal to [`ProcessApi::pid`] for an ordinary
    /// process, the group leader's TID for a thread.
    fn tgid(&self) -> u32 {
        self.pid()
    }

    /// `futex(2)` `FUTEX_WAIT`: park the current thread until woken on `addr`
    /// (or until `timeout_ms` elapses, then `ETIMEDOUT`).
    ///
    /// The caller has already compared the word (`EAGAIN` on mismatch).
    fn futex_wait(
        &mut self,
        _addr: u64,
        _val: u32,
        _private: bool,
        _timeout_ms: Option<u64>,
    ) -> Result<(), Errno> {
        Err(Errno::NoSys)
    }

    /// `futex(2)` `FUTEX_WAKE`: wake up to `max` waiters on `addr`, returning
    /// how many were woken.
    fn futex_wake(&mut self, _addr: u64, _max: usize, _private: bool) -> Result<usize, Errno> {
        Err(Errno::NoSys)
    }

    /// `wait4(2)`.
    ///
    /// Returns `Some((pid, wait_status))` for a reaped child and `None` when
    /// there is nothing to reap (only valid with `WNOHANG`). Without `WNOHANG`
    /// the implementation blocks until a child exits.
    fn wait4(&mut self, _pid: i32, _options: i32) -> Result<Option<(u32, i32)>, Errno> {
        Err(Errno::NoSys)
    }
}

/// Monotonic and wall-clock time as seen by the syscall layer.
///
/// The runner supplies it (the kernel wraps the generic timer and the RTC);
/// clocks are read lazily so a syscall observes the time at call time.
pub trait Clock {
    /// Milliseconds since boot (never goes backwards).
    fn monotonic_ms(&self) -> u64;
    /// Milliseconds since the Unix epoch (RTC/PL031).
    fn realtime_ms(&self) -> u64;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A table that implements only the required methods; `readdir`, `ioctl`
    /// and `pipe` must fall back to their defaults.
    struct Minimal;

    impl FileTable for Minimal {
        fn open(&mut self, _path: &str, _flags: u32, _mode: u32) -> Result<i32, Errno> {
            Err(Errno::NoSys)
        }

        fn close(&mut self, _fd: i32) -> Result<(), Errno> {
            Err(Errno::BadF)
        }

        fn fd(&mut self, _fd: i32) -> Result<&mut dyn File, Errno> {
            Err(Errno::BadF)
        }

        fn dup(&mut self, _fd: i32) -> Result<i32, Errno> {
            Err(Errno::BadF)
        }

        fn dup2(&mut self, _old: i32, _new: i32) -> Result<i32, Errno> {
            Err(Errno::BadF)
        }
    }

    #[test]
    fn optional_file_table_operations_default_to_unsupported() {
        let mut table = Minimal;
        assert_eq!(table.readdir(0, &mut [0u8; 32]), Err(Errno::NotTy));
        assert_eq!(table.ioctl(0, 0x5401, 0), Err(Errno::NotTy));
        assert_eq!(table.pipe(), Err(Errno::NoSys));
        assert_eq!(table.mmap(0, 0), Err(Errno::NotSupp));
        assert_eq!(table.fsync(0), Err(Errno::NoSys));
        assert_eq!(table.mkdir("/tmp/x", 0o755), Err(Errno::NoSys));
    }
}
