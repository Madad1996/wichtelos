//! VFS framework tests with a mock `FsOps` module table.
//!
//! No FAT (or any other filesystem implementation) is compiled into the VFS;
//! the framework only sees the module ABI. This mock exercises registration,
//! mounting, path resolution and the FileTable on top of it.

use std::collections::BTreeMap;
use std::sync::Mutex;

use rkos_module_abi::{FsFileType, FsOps, FsStat};
use rkos_vfs::{Errno, FileTable, FileTableState, Vfs};

const O_RDONLY: u32 = 0;
const O_RDWR: u32 = 2;
const O_CREAT: u32 = 0o100;
const O_TRUNC: u32 = 0o1000;

#[derive(Clone)]
enum Node {
    File(Vec<u8>),
    Dir,
}

struct MockFs {
    nodes: BTreeMap<String, Node>,
    handles: BTreeMap<i32, (String, bool)>,
    next_handle: i32,
    /// Number of module-level `fsync` calls (checked by the close test).
    fsyncs: u64,
    /// Paths passed to the module's `mkdir` entry point.
    mkdirs: Vec<String>,
}

impl MockFs {
    fn new() -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert(String::from("/"), Node::Dir);
        Self {
            nodes,
            handles: BTreeMap::new(),
            next_handle: 1,
            fsyncs: 0,
            mkdirs: Vec::new(),
        }
    }

    fn stat(&self, path: &str) -> Result<FsStat, i32> {
        let node = self.nodes.get(path).ok_or(-2)?;
        let is_dir = matches!(node, Node::Dir);
        Ok(FsStat {
            file_type: if is_dir {
                FsFileType::Directory as u32
            } else {
                FsFileType::File as u32
            },
            mode: if is_dir { 0o040755 } else { 0o100644 },
            size: match node {
                Node::File(data) => data.len() as u64,
                Node::Dir => 0,
            },
            inode: 0,
            mtime_ms: 0,
        })
    }

    fn parent_exists(&self, path: &str) -> bool {
        let Some(parent) = path
            .rsplit_once('/')
            .map(|(parent, _)| if parent.is_empty() { "/" } else { parent })
        else {
            return false;
        };
        matches!(self.nodes.get(parent), Some(Node::Dir))
    }

    fn create(&mut self, path: &str, dir: bool) -> Result<(), i32> {
        if self.nodes.contains_key(path) {
            return Err(-17); // EEXIST
        }
        if !self.parent_exists(path) {
            return Err(-2);
        }
        self.nodes.insert(
            String::from(path),
            if dir {
                Node::Dir
            } else {
                Node::File(Vec::new())
            },
        );
        Ok(())
    }

    fn readdir(&self, path: &str) -> Result<Vec<(u8, String)>, i32> {
        if !matches!(self.nodes.get(path), Some(Node::Dir)) {
            return Err(-20); // ENOTDIR
        }
        let prefix = if path == "/" {
            String::from("/")
        } else {
            format!("{path}/")
        };
        let mut out = Vec::new();
        for (candidate, node) in &self.nodes {
            if candidate == path {
                continue;
            }
            let Some(rest) = candidate.strip_prefix(&prefix) else {
                continue;
            };
            if rest.is_empty() || rest.contains('/') {
                continue;
            }
            out.push((
                match node {
                    Node::Dir => FsFileType::Directory as u8,
                    Node::File(_) => FsFileType::File as u8,
                },
                rest.to_string(),
            ));
        }
        Ok(out)
    }
}

static MOCK: Mutex<Option<MockFs>> = Mutex::new(None);
static TEST_LOCK: Mutex<()> = Mutex::new(());
static OPEN_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn with_mock<R>(f: impl FnOnce(&mut MockFs) -> R) -> Option<R> {
    let mut guard = MOCK.lock().unwrap();
    guard.as_mut().map(f)
}

fn path_str<'a>(path: *const u8) -> Option<&'a str> {
    if path.is_null() {
        return None;
    }
    unsafe { std::ffi::CStr::from_ptr(path as *const std::ffi::c_char) }
        .to_str()
        .ok()
}

extern "C" fn open(path: *const u8, flags: u32, _mode: u32) -> i32 {
    OPEN_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let Some(path) = path_str(path) else {
        return -22;
    };
    with_mock(|fs| {
        if !fs.nodes.contains_key(path) {
            if flags & O_CREAT == 0 {
                return -2;
            }
            if let Err(error) = fs.create(path, false) {
                return error;
            }
        }
        if flags & O_TRUNC != 0 && flags & 3 != O_RDONLY {
            if let Some(Node::File(data)) = fs.nodes.get_mut(path) {
                data.clear();
            }
        }
        let handle = fs.next_handle;
        fs.next_handle += 1;
        fs.handles
            .insert(handle, (String::from(path), flags & 3 != O_RDONLY));
        handle
    })
    .unwrap_or(-19)
}

extern "C" fn close(handle: i32) -> i32 {
    with_mock(|fs| {
        if fs.handles.remove(&handle).is_some() {
            0
        } else {
            -9
        }
    })
    .unwrap_or(-19)
}

extern "C" fn read(handle: i32, offset: u64, buf: *mut u8, len: usize) -> isize {
    if buf.is_null() {
        return -14;
    }
    with_mock(|fs| {
        let Some((path, _)) = fs.handles.get(&handle) else {
            return -9;
        };
        let Some(Node::File(data)) = fs.nodes.get(path) else {
            return -21;
        };
        let offset = match usize::try_from(offset) {
            Ok(offset) => offset,
            Err(_) => return -22,
        };
        let count = len.min(data.len().saturating_sub(offset));
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr().add(offset), buf, count);
        }
        count as isize
    })
    .unwrap_or(-19)
}

extern "C" fn write(handle: i32, offset: u64, buf: *const u8, len: usize) -> isize {
    if buf.is_null() {
        return -14;
    }
    with_mock(|fs| {
        let Some((path, writable)) = fs.handles.get(&handle) else {
            return -9;
        };
        if !*writable {
            return -9;
        }
        let Some(Node::File(data)) = fs.nodes.get_mut(path) else {
            return -21;
        };
        let offset = match usize::try_from(offset) {
            Ok(offset) => offset,
            Err(_) => return -22,
        };
        let end = match offset.checked_add(len) {
            Some(end) => end,
            None => return -22,
        };
        if data.len() < end {
            data.resize(end, 0);
        }
        unsafe {
            std::ptr::copy_nonoverlapping(buf, data.as_mut_ptr().add(offset), len);
        }
        len as isize
    })
    .unwrap_or(-19)
}

extern "C" fn readdir(handle: i32, offset: u64, buf: *mut u8, len: usize) -> isize {
    if buf.is_null() {
        return -14;
    }
    with_mock(|fs| {
        let Some((path, _)) = fs.handles.get(&handle) else {
            return -9;
        };
        let entries = match fs.readdir(path) {
            Ok(entries) => entries,
            Err(error) => return error as isize,
        };
        let mut packed = Vec::new();
        for (kind, name) in entries {
            packed.push(kind);
            packed.extend_from_slice(&(name.len() as u32).to_le_bytes());
            packed.extend_from_slice(name.as_bytes());
        }
        let offset = match usize::try_from(offset) {
            Ok(offset) => offset,
            Err(_) => return -22,
        };
        if offset >= packed.len() {
            return 0;
        }
        let count = len.min(packed.len() - offset);
        unsafe {
            std::ptr::copy_nonoverlapping(packed.as_ptr().add(offset), buf, count);
        }
        count as isize
    })
    .unwrap_or(-19)
}

extern "C" fn stat(path: *const u8, out: *mut FsStat) -> i32 {
    let Some(path) = path_str(path) else {
        return -22;
    };
    if out.is_null() {
        return -14;
    }
    with_mock(|fs| match fs.stat(path) {
        Ok(stat) => {
            unsafe { *out = stat };
            0
        }
        Err(error) => error,
    })
    .unwrap_or(-19)
}

extern "C" fn mkdir(path: *const u8, _mode: u32) -> i32 {
    let Some(path) = path_str(path) else {
        return -22;
    };
    with_mock(|fs| match fs.create(path, true) {
        Ok(()) => {
            fs.mkdirs.push(String::from(path));
            0
        }
        Err(error) => error,
    })
    .unwrap_or(-19)
}

extern "C" fn unlink(path: *const u8) -> i32 {
    let Some(path) = path_str(path) else {
        return -22;
    };
    with_mock(|fs| {
        let prefix = format!("{path}/");
        if fs
            .nodes
            .keys()
            .any(|candidate| candidate.starts_with(&prefix))
        {
            return -16; // EBUSY
        }
        if fs.nodes.remove(path).is_some() {
            0
        } else {
            -2
        }
    })
    .unwrap_or(-19)
}

extern "C" fn rename(from: *const u8, to: *const u8) -> i32 {
    let (Some(from), Some(to)) = (path_str(from), path_str(to)) else {
        return -22;
    };
    with_mock(|fs| {
        if fs.nodes.contains_key(to) {
            return -17;
        }
        let Some(node) = fs.nodes.remove(from) else {
            return -2;
        };
        fs.nodes.insert(String::from(to), node);
        0
    })
    .unwrap_or(-19)
}

extern "C" fn fsync(_handle: i32) -> i32 {
    let _ = with_mock(|fs| fs.fsyncs += 1);
    0
}

struct SyncFsOps(FsOps);
// SAFETY: test-only immutable table; `MOCK` guards all state.
unsafe impl Sync for SyncFsOps {}

#[allow(clippy::manual_c_str_literals)]
static FSOPS: SyncFsOps = SyncFsOps(FsOps {
    name: b"mockfs\0".as_ptr(),
    open,
    close,
    read,
    write,
    readdir,
    stat,
    mkdir,
    unlink,
    rename,
    fsync,
});

fn setup() -> Vfs<'static> {
    *MOCK.lock().unwrap() = Some(MockFs::new());
    let mut vfs = Vfs::empty();
    vfs.register_fs("mockfs", &FSOPS.0).unwrap();
    vfs.mount_module("/mnt", "mockfs").unwrap();
    vfs
}

#[test]
fn registers_and_mounts_a_module_filesystem() {
    let _serial = TEST_LOCK.lock().unwrap();
    let mut vfs = Vfs::empty();
    *MOCK.lock().unwrap() = Some(MockFs::new());
    assert_eq!(vfs.mount_module("/mnt", "missing"), Err(Errno::NoDev));
    vfs.register_fs("mockfs", &FSOPS.0).unwrap();
    assert_eq!(vfs.registered_filesystems(), ["mockfs"]);
    let id = vfs.mount_module("/mnt", "mockfs").unwrap();
    assert!(vfs.is_dir("/mnt"));
    vfs.write_file("/mnt/hello.txt", b"hello module").unwrap();
    assert_eq!(vfs.read_file("/mnt/hello.txt").unwrap(), b"hello module");
    assert_eq!(vfs.list("/mnt").unwrap()[0].name, "hello.txt");
    vfs.unmount(id).unwrap();
    assert_eq!(vfs.mount_points(), Vec::<&str>::new());
}

#[test]
fn mkdir_passes_the_mount_relative_path_and_flushes() {
    let _serial = TEST_LOCK.lock().unwrap();
    let vfs = setup();
    let fsyncs_before = with_mock(|fs| fs.fsyncs).unwrap();
    vfs.mkdir("/mnt/neu", 0o755).unwrap();
    // The module filesystem is mounted at `/mnt`, so its FsOps sees `/neu`,
    // never the full VFS path.
    assert_eq!(
        with_mock(|fs| fs.mkdirs.clone()),
        Some(vec![String::from("/neu")])
    );
    // An explicit flush persists the new directory; there is no descriptor
    // whose close could do it (FAT keeps a write-back sector cache).
    assert_eq!(with_mock(|fs| fs.fsyncs), Some(fsyncs_before + 1));
    assert!(vfs.is_dir("/mnt/neu"));
    assert!(vfs.stat("/mnt/neu").unwrap().is_dir);
}

#[test]
fn path_api_and_filetable_work_on_module_fs() {
    let _serial = TEST_LOCK.lock().unwrap();
    let vfs = setup();
    vfs.mkdir("/mnt/dir", 0o755).unwrap();
    vfs.write_file("/mnt/dir/a.txt", b"a").unwrap();
    vfs.write_file("/mnt/dir/b.txt", b"bb").unwrap();
    let mut names: Vec<String> = vfs
        .list("/mnt/dir")
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    names.sort();
    assert_eq!(names, ["a.txt", "b.txt"]);

    vfs.rename("/mnt/dir/a.txt", "/mnt/dir/c.txt").unwrap();
    assert_eq!(vfs.read_file("/mnt/dir/c.txt").unwrap(), b"a");
    assert_eq!(vfs.stat("/mnt/dir/a.txt").unwrap_err(), Errno::NoEnt);

    vfs.remove("/mnt/dir/c.txt").unwrap();
    assert_eq!(vfs.stat("/mnt/dir/c.txt").unwrap_err(), Errno::NoEnt);

    let mut table = FileTableState::new(vfs);
    let fd = table.open("/mnt/dir/b.txt", O_RDONLY, 0).unwrap();
    let mut buf = [0u8; 2];
    assert_eq!(table.fd(fd).unwrap().read(&mut buf).unwrap(), 2);
    assert_eq!(&buf, b"bb");
    assert_eq!(table.close(fd), Ok(()));
}

#[test]
fn disk_alias_and_registration_lifecycle() {
    let _serial = TEST_LOCK.lock().unwrap();
    *MOCK.lock().unwrap() = Some(MockFs::new());
    let mut vfs = Vfs::empty();
    vfs.register_fs("mockfs", &FSOPS.0).unwrap();
    let id = vfs.mount_disk_module("mockfs").unwrap();
    vfs.write_file("/disk/keep.txt", b"persistent").unwrap();
    assert_eq!(vfs.read_file("/disk/keep.txt").unwrap(), b"persistent");
    vfs.unmount(id).unwrap();
    assert_eq!(vfs.unregister_fs("mockfs"), Ok(()));
    assert_eq!(vfs.unregister_fs("mockfs"), Err(Errno::NoEnt));
}

#[test]
fn filetable_close_flushes_the_descriptor() {
    let _serial = TEST_LOCK.lock().unwrap();
    let vfs = setup();
    let mut table = FileTableState::new(vfs);
    let fd = table
        .open("/mnt/flush.txt", O_CREAT | O_RDWR, 0o644)
        .unwrap();
    table.fd(fd).unwrap().write(b"x").unwrap();
    // A plain `close` must flush: the FAT module keeps a write-back cache and
    // apps are not required to call `fsync` themselves.
    assert_eq!(with_mock(|fs| fs.fsyncs), Some(0));
    table.close(fd).unwrap();
    assert_eq!(with_mock(|fs| fs.fsyncs), Some(1));
}

#[test]
fn filetable_create_write_truncate_on_module() {
    let _serial = TEST_LOCK.lock().unwrap();
    let vfs = setup();
    let mut table = FileTableState::new(vfs);
    let fd = table
        .open("/mnt/new.txt", 0o100 | O_RDWR | O_TRUNC, 0o644)
        .unwrap();
    table.fd(fd).unwrap().write(b"hello").unwrap();
    table.fsync(fd).unwrap();
    table.fd(fd).unwrap().seek(0, 0).unwrap();
    let mut buf = [0u8; 5];
    assert_eq!(table.fd(fd).unwrap().read(&mut buf).unwrap(), 5);
    assert_eq!(&buf, b"hello");
    assert_eq!(table.vfs().read_file("/mnt/new.txt").unwrap(), b"hello");
    let _ = O_RDONLY;
}

#[test]
fn one_mib_in_512_byte_chunks_reuses_the_module_handle() {
    use std::sync::atomic::Ordering;

    let _serial = TEST_LOCK.lock().unwrap();
    let vfs = setup();
    let data: Vec<u8> = (0..1024 * 1024)
        .map(|index| (index as u8).wrapping_mul(29).wrapping_add(3))
        .collect();
    vfs.write_file("/mnt/big.bin", &data).unwrap();
    OPEN_COUNT.store(0, Ordering::Relaxed);

    let mut read = Vec::new();
    let mut offset = 0usize;
    while offset < data.len() {
        let end = (offset + 512).min(data.len());
        let mut chunk = vec![0u8; end - offset];
        let n = vfs.read("/mnt/big.bin", offset as u64, &mut chunk).unwrap();
        assert_eq!(n, chunk.len());
        read.extend_from_slice(&chunk);
        offset = end;
    }
    assert_eq!(read, data);
    assert!(
        OPEN_COUNT.load(Ordering::Relaxed) <= 2,
        "ModuleFs reopened the module handle per chunk: {}",
        OPEN_COUNT.load(Ordering::Relaxed)
    );

    for chunk_size in [4096usize, 65536] {
        let mut offset = 0usize;
        while offset < data.len() {
            let end = (offset + chunk_size).min(data.len());
            let mut chunk = vec![0u8; end - offset];
            let n = vfs.read("/mnt/big.bin", offset as u64, &mut chunk).unwrap();
            assert_eq!(n, chunk.len());
            assert_eq!(chunk, data[offset..end]);
            offset = end;
        }
    }

    for small_len in [4096usize, 16384] {
        let path = format!("/mnt/small-{small_len}.bin");
        let small: Vec<u8> = (0..small_len).map(|i| (i as u8).wrapping_add(1)).collect();
        vfs.write_file(&path, &small).unwrap();
        let mut got = Vec::new();
        let mut offset = 0usize;
        while offset < small.len() {
            let end = (offset + 512).min(small.len());
            let mut chunk = vec![0u8; end - offset];
            assert_eq!(
                vfs.read(&path, offset as u64, &mut chunk).unwrap(),
                chunk.len()
            );
            got.extend_from_slice(&chunk);
            offset = end;
        }
        assert_eq!(got, small);
    }

    // Re-open/read/close ten times, every time from offset 0.
    for _ in 0..10 {
        let file = vfs.read_file("/mnt/big.bin").unwrap();
        assert_eq!(file.len(), data.len());
        assert_eq!(file[..16], data[..16]);
    }
}

#[test]
fn exact_256k_last_block_via_module_and_openfile() {
    let _serial = TEST_LOCK.lock().unwrap();
    let path = String::from("/mnt/exact-256k.bin");
    let data: Vec<u8> = (0..262144)
        .map(|index| (index as u8).wrapping_mul(17).wrapping_add(9))
        .collect();
    let vfs = setup();
    vfs.write_file(&path, &data).unwrap();

    // Path-level: ModuleFs::read via Vfs::read in exactly 4096-byte chunks.
    let mut total = 0usize;
    let mut last = 0usize;
    let mut chunk = [0u8; 4096];
    loop {
        let n = vfs.read(&path, total as u64, &mut chunk).unwrap();
        if n == 0 {
            break;
        }
        assert_eq!(n, 4096, "short chunk at {total}");
        total += n;
        last = n;
    }
    assert_eq!(total, 262144);
    assert_eq!(last, 4096, "the last full block must be read");
    assert_eq!(vfs.read_file(&path).unwrap().len(), 262144);

    // OpenFile/FileTable-level: same file through the fd path.
    let mut table = rkos_vfs::FileTableState::new(vfs);
    let fd = table.open(&path, O_RDONLY, 0).unwrap();
    let mut total = 0usize;
    loop {
        let n = table.fd(fd).unwrap().read(&mut chunk).unwrap();
        if n == 0 {
            break;
        }
        total += n;
    }
    assert_eq!(total, 262144);
}
