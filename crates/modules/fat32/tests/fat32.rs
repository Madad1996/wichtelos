//! Host tests for the FAT32 core inside the module crate.
//!
//! The image is produced by a tiny FAT32 formatter in this file (8 MiB, two
//! FATs, one sector per cluster, empty root directory); the core is exercised
//! through the same inode-based `Fs` trait the FsOps adapter uses.

use std::cell::RefCell;
use std::rc::Rc;

use rkos_fs_fat32::{BlockDevice, FatFs, Fs, MemBlockDevice, S_IFMT, S_IFDIR, S_IFREG};

const SECTOR: usize = 512;
const TOTAL_SECTORS: u32 = 16384; // 8 MiB
const RESERVED: u32 = 32;
const NUM_FATS: u32 = 2;
const FAT_SECTORS: u32 = 126;
const ROOT_CLUSTER: u32 = 2;

fn fat32_image() -> Vec<u8> {
    let mut image = vec![0u8; TOTAL_SECTORS as usize * SECTOR];
    {
        let boot = &mut image[..SECTOR];
        boot[0] = 0xEB;
        boot[1] = 0x3C;
        boot[2] = 0x90;
        boot[3..11].copy_from_slice(b"RKOSFAT ");
        boot[11..13].copy_from_slice(&512u16.to_le_bytes());
        boot[13] = 1;
        boot[14..16].copy_from_slice(&(RESERVED as u16).to_le_bytes());
        boot[16] = NUM_FATS as u8;
        boot[21] = 0xF8;
        boot[24..26].copy_from_slice(&32u16.to_le_bytes());
        boot[26..28].copy_from_slice(&64u16.to_le_bytes());
        boot[32..36].copy_from_slice(&TOTAL_SECTORS.to_le_bytes());
        boot[36..40].copy_from_slice(&FAT_SECTORS.to_le_bytes());
        boot[44..48].copy_from_slice(&ROOT_CLUSTER.to_le_bytes());
        boot[64] = 0x80;
        boot[66] = 0x29;
        boot[71..82].copy_from_slice(b"RKOSDATA   ");
        boot[82..90].copy_from_slice(b"FAT32   ");
        boot[510] = 0x55;
        boot[511] = 0xAA;
    }
    for copy in 0..NUM_FATS {
        let base = (RESERVED + copy * FAT_SECTORS) as usize * SECTOR;
        for (index, value) in [(0u32, 0x0FFF_FFF8u32), (1, 0x0FFF_FFFF), (2, 0x0FFF_FFFF)] {
            let at = base + index as usize * 4;
            image[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
    }
    image
}

fn mount() -> (FatFs, Rc<RefCell<Vec<u8>>>) {
    let device = MemBlockDevice::from_image(fat32_image());
    let mirror = device.handle();
    let fs = FatFs::new(Box::new(device)).expect("FAT32 mount");
    (fs, mirror)
}

fn free_clusters(image: &Rc<RefCell<Vec<u8>>>) -> usize {
    let data = image.borrow();
    let start = RESERVED as usize * SECTOR;
    let capacity = FAT_SECTORS as usize * SECTOR / 4;
    let mut free = 0;
    for cluster in 2..capacity {
        let at = start + cluster * 4;
        let entry = u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) & 0x0FFF_FFFF;
        if entry == 0 {
            free += 1;
        }
    }
    free
}

fn write_file(fs: &FatFs, path: &str, data: &[u8]) {
    let ino = match fs.lookup(path) {
        Ok(ino) => ino,
        Err(_) => fs.create(path, 0o644).expect("create"),
    };
    fs.truncate(ino, 0).expect("truncate");
    let mut offset = 0usize;
    while offset < data.len() {
        let written = fs.write(ino, offset as u64, &data[offset..]).expect("write");
        assert!(written > 0);
        offset += written;
    }
    fs.fsync(ino).expect("fsync");
}

fn read_file(fs: &FatFs, path: &str) -> Vec<u8> {
    let ino = fs.lookup(path).expect("lookup");
    let stat = fs.stat(ino).expect("stat");
    let mut data = vec![0u8; stat.size as usize];
    let read = fs.read(ino, 0, &mut data).expect("read");
    data.truncate(read);
    data
}

fn names(fs: &FatFs, path: &str) -> Vec<String> {
    let ino = fs.lookup(path).expect("lookup");
    fs.entries(ino)
        .expect("entries")
        .into_iter()
        .map(|entry| entry.name)
        .collect()
}

#[test]
fn mounts_an_empty_fat32_image() {
    let (fs, _image) = mount();
    let stat = fs.stat(fs.lookup("/").unwrap()).unwrap();
    assert!(stat.is_dir);
    assert_eq!(stat.mode & S_IFMT, S_IFDIR);
    assert!(names(&fs, "/").is_empty());
}

#[test]
fn writes_reads_and_lists_lfn_and_83_names() {
    let (fs, _image) = mount();
    write_file(&fs, "/hello.txt", b"hello");
    assert_eq!(read_file(&fs, "/hello.txt"), b"hello");
    let stat = fs.stat(fs.lookup("/hello.txt").unwrap()).unwrap();
    assert_eq!(stat.size, 5);
    assert_eq!(stat.mode & S_IFMT, S_IFREG);

    let long = "A long file name with spaces.txt";
    write_file(&fs, &format!("/{long}"), b"long");
    assert_eq!(read_file(&fs, &format!("/{long}")), b"long");
    write_file(&fs, "/README.TXT", b"short");
    write_file(&fs, "/Long file one.txt", b"one");
    write_file(&fs, "/Long file two.txt", b"two");
    let listing = names(&fs, "/");
    for expected in ["hello.txt", long, "README.TXT", "Long file one.txt", "Long file two.txt"] {
        assert!(listing.iter().any(|name| name == expected), "{expected} missing in {listing:?}");
    }

    fs.mkdir("/docs", 0o755).unwrap();
    write_file(&fs, "/docs/readme.txt", b"nested");
    assert_eq!(read_file(&fs, "/docs/readme.txt"), b"nested");
    assert_eq!(names(&fs, "/docs"), ["readme.txt"]);
}

/// The VFS flushes a fresh directory explicitly (`Vfs::mkdir` -> `Fs::fsync`)
/// because there is no descriptor whose close could do it. This test snapshots
/// the image right after that flush, before `Drop` could hide a missing write.
#[test]
fn mkdir_survives_a_remount_after_fsync() {
    let (fs, image) = mount();
    let docs = fs.mkdir("/docs", 0o755).unwrap();
    fs.fsync(docs).unwrap();
    let snapshot = image.borrow().clone();
    drop(fs);

    let remounted =
        FatFs::new(Box::new(MemBlockDevice::from_image(snapshot))).expect("remount");
    assert!(remounted.lookup("/docs").is_ok(), "directory lost on remount");
    assert!(names(&remounted, "/").iter().any(|name| name == "docs"));
    assert!(remounted.stat(remounted.lookup("/docs").unwrap()).unwrap().is_dir);
}

#[test]
fn overwrites_truncates_and_writes_sparse_gaps() {
    let (fs, _image) = mount();
    write_file(&fs, "/file.bin", b"0123456789");
    write_file(&fs, "/file.bin", b"abc");
    assert_eq!(read_file(&fs, "/file.bin"), b"abc");

    let ino = fs.lookup("/file.bin").unwrap();
    fs.write(ino, 4, b"z").unwrap();
    assert_eq!(read_file(&fs, "/file.bin"), b"abc\0z");
    fs.truncate(ino, 2).unwrap();
    assert_eq!(read_file(&fs, "/file.bin"), b"ab");
}

#[test]
fn renames_moves_and_deletes_files_and_directories() {
    let (fs, _image) = mount();
    write_file(&fs, "/a.txt", b"a");
    write_file(&fs, "/b.txt", b"b");
    fs.mkdir("/dir", 0o755).unwrap();

    fs.rename("/a.txt", "/c.txt").unwrap();
    assert_eq!(read_file(&fs, "/c.txt"), b"a");
    assert!(fs.lookup("/a.txt").is_err());

    fs.rename("/c.txt", "/dir/c.txt").unwrap();
    assert_eq!(read_file(&fs, "/dir/c.txt"), b"a");
    assert!(!names(&fs, "/").contains(&"c.txt".to_string()));

    fs.mkdir("/renamed", 0o755).unwrap();
    write_file(&fs, "/renamed/inner.txt", b"inner");
    fs.rename("/renamed", "/moved").unwrap();
    assert_eq!(read_file(&fs, "/moved/inner.txt"), b"inner");
    assert!(fs.lookup("/renamed").is_err());

    fs.unlink("/moved/inner.txt").unwrap();
    fs.unlink("/moved").unwrap();
    assert!(fs.lookup("/moved").is_err());
    fs.unlink("/b.txt").unwrap();
    assert!(fs.lookup("/b.txt").is_err());
}

#[test]
fn frees_clusters_on_delete_and_reuses_them() {
    let (fs, image) = mount();
    let before = free_clusters(&image);
    let data = vec![0x5Au8; 4096];
    write_file(&fs, "/big.bin", &data);
    let during = free_clusters(&image);
    assert!(during < before);
    assert_eq!(read_file(&fs, "/big.bin"), data);

    fs.unlink("/big.bin").unwrap();
    fs.fsync(1).unwrap();
    assert_eq!(free_clusters(&image), before);

    write_file(&fs, "/again.bin", b"again");
    assert_eq!(read_file(&fs, "/again.bin"), b"again");
}

#[test]
fn persists_across_remount() {
    let device = MemBlockDevice::from_image(fat32_image());
    let image = device.handle();
    let fs = FatFs::new(Box::new(device)).unwrap();
    write_file(&fs, "/keep.txt", b"survives");
    fs.mkdir("/keep", 0o755).unwrap();
    write_file(&fs, "/keep/child.txt", b"child");
    fs.fsync(1).unwrap();
    drop(fs);

    let device = MemBlockDevice::from_image(image.borrow().clone());
    let fs = FatFs::new(Box::new(device)).unwrap();
    assert_eq!(read_file(&fs, "/keep.txt"), b"survives");
    assert_eq!(read_file(&fs, "/keep/child.txt"), b"child");
}

#[test]
fn rejects_non_fat_images() {
    let device = MemBlockDevice::new(128);
    assert!(FatFs::new(Box::new(device)).is_err());

    let mut image = fat32_image();
    image[11] = 0x34; // bytes per sector != 512
    let device = MemBlockDevice::from_image(image);
    assert!(FatFs::new(Box::new(device)).is_err());
}

#[test]
fn sector_device_contract() {
    let mut device = MemBlockDevice::new(16);
    assert_eq!(device.sector_count(), 16);
    let mut sector = [0u8; 512];
    sector[7] = 0x42;
    device.write_sector(3, &sector).unwrap();
    let mut read = [0u8; 512];
    device.read_sector(3, &mut read).unwrap();
    assert_eq!(read[7], 0x42);
    assert!(device.read_sector(99, &mut read).is_err());
    assert!(device.write_sector(3, &[0u8; 10]).is_err());
    device.flush().unwrap();
}

#[test]
fn eof_reads_return_the_final_cluster() {
    let (fs, _image) = mount();
    let cluster = 512usize;
    let data: Vec<u8> = (0..(2 * cluster)).map(|i| (i % 251) as u8).collect();
    write_file(&fs, "/exact.bin", &data);
    let ino = fs.lookup("/exact.bin").unwrap();
    let mut buf = vec![0u8; data.len()];
    let n = fs.read(ino, 0, &mut buf).unwrap();
    assert_eq!(n, data.len(), "exact multiple of the cluster size");
    assert_eq!(buf, data);

    let mut partial = data.clone();
    partial.extend((0..100).map(|i| (i % 251) as u8));
    write_file(&fs, "/partial.bin", &partial);
    let ino = fs.lookup("/partial.bin").unwrap();
    let mut buf = vec![0u8; partial.len()];
    let n = fs.read(ino, 0, &mut buf).unwrap();
    assert_eq!(n, partial.len(), "partial final cluster");
    assert_eq!(buf, partial);
}

#[test]
fn eof_chunked_reads_include_the_last_full_request() {
    let (fs, _image) = mount();
    let size = 2 * 512usize;
    let data: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
    write_file(&fs, "/chunks.bin", &data);
    let ino = fs.lookup("/chunks.bin").unwrap();

    for chunk in [512usize, 1024, 4096] {
        let mut offset = 0usize;
        let mut got = Vec::new();
        while offset < size {
            let want = (size - offset).min(chunk);
            let mut buf = vec![0u8; want];
            let n = fs.read(ino, offset as u64, &mut buf).unwrap();
            assert_eq!(n, want, "chunk={chunk} off={offset} must read full rest");
            got.extend_from_slice(&buf);
            offset += n;
        }
        assert_eq!(got, data);
        assert_eq!(fs.read(ino, size as u64, &mut [0u8; 16]).unwrap(), 0);
        assert_eq!(fs.read(ino, size as u64 + 1, &mut [0u8; 16]).unwrap(), 0);
    }
}
