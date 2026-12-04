//! AF_UNIX socket ABI used by the Mini-Surface protocol (`docs/SURFACE.md`).
//!
//! The syscall layer parses the userland structures (`sockaddr_un`, `msghdr`,
//! `iovec`, `cmsghdr`) and hands plain slices to [`crate::FileTable`]. No
//! surface/window knowledge lives here: a socket is just an fd.

/// `AF_UNIX`.
pub const AF_UNIX: i32 = 1;
/// `SOCK_STREAM`.
pub const SOCK_STREAM: i32 = 1;
/// `SOCK_DGRAM`.
pub const SOCK_DGRAM: i32 = 2;
/// `SOCK_SEQPACKET` (the Mini-Surface transport).
pub const SOCK_SEQPACKET: i32 = 5;
/// `SOL_SOCKET`.
pub const SOL_SOCKET: i32 = 1;
/// `SCM_RIGHTS` (fd passing).
pub const SCM_RIGHTS: i32 = 1;
/// `MSG_DONTWAIT`.
pub const MSG_DONTWAIT: u64 = 0x40;
/// `MSG_NOSIGNAL`.
pub const MSG_NOSIGNAL: u64 = 0x4000;
/// `MSG_CMSG_CLOEXEC`.
pub const MSG_CMSG_CLOEXEC: u64 = 0x4000_0000;
/// `MFD_CLOEXEC`.
pub const MFD_CLOEXEC: u32 = 1;
/// `MFD_ALLOW_SEALING`.
pub const MFD_ALLOW_SEALING: u32 = 2;

/// `sizeof(struct sockaddr_un)`.
pub const SOCKADDR_UN_SIZE: usize = 110;
/// Maximum socket path length (`sun_path`).
pub const SUN_PATH_MAX: usize = 108;
/// `sizeof(struct msghdr)` on aarch64.
pub const MSGHDR_SIZE: usize = 56;
/// `sizeof(struct iovec)`.
pub const IOVEC_SIZE: usize = 16;
/// `sizeof(struct cmsghdr)`.
pub const CMSGHDR_SIZE: usize = 16;
/// Upper bound on fds per `SCM_RIGHTS` message.
pub const MAX_FDS_PER_MSG: usize = 64;

/// `struct iovec`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IoVec {
    /// User address of the buffer.
    pub base: u64,
    /// Buffer length.
    pub len: u64,
}

const _: () = assert!(core::mem::size_of::<IoVec>() == IOVEC_SIZE);

/// `struct msghdr` (aarch64 layout, 56 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MsgHdr {
    pub name: u64,
    pub namelen: u32,
    pub _pad1: u32,
    pub iov: u64,
    pub iovlen: u64,
    pub control: u64,
    pub controllen: u64,
    pub flags: u32,
    pub _pad2: u32,
}

const _: () = assert!(core::mem::size_of::<MsgHdr>() == MSGHDR_SIZE);

/// `struct cmsghdr`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CmsgHdr {
    /// Total control message size including this header.
    pub len: u64,
    /// `SOL_SOCKET`.
    pub level: i32,
    /// `SCM_RIGHTS` for fd passing.
    pub kind: i32,
}

const _: () = assert!(core::mem::size_of::<CmsgHdr>() == CMSGHDR_SIZE);
