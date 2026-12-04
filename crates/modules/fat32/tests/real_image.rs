//! Real FAT32 image from `build/showcase-data.img` (file-backed block device).
//!
//! #[ignore] because it needs the shipped data image:
//!   RKOS_TEST_IMAGE=build/showcase-data.img \
//!     cargo test -p rkos-fs-fat32 --test real_image -- --ignored --nocapture

use std::cell::RefCell;
use std::fs;
use std::rc::Rc;

use rkos_fs_fat32::{BlockDevice, FatFs, Fs};

struct FileDevice {
    data: Rc<RefCell<Vec<u8>>>,
}

impl FileDevice {
    fn open(path: &str) -> Self {
        Self {
            data: Rc::new(RefCell::new(fs::read(path).expect("read image"))),
        }
    }
}

impl BlockDevice for FileDevice {
    fn read_sector(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), rkos_fs_fat32::Errno> {
        let data = self.data.borrow();
        let start = usize::try_from(lba).map_err(|_| rkos_fs_fat32::Errno::Inval)? * 512;
        let end = start + 512;
        let source = data.get(start..end).ok_or(rkos_fs_fat32::Errno::Range)?;
        buf.copy_from_slice(source);
        Ok(())
    }
    fn write_sector(&mut self, lba: u64, buf: &[u8]) -> Result<(), rkos_fs_fat32::Errno> {
        let mut data = self.data.borrow_mut();
        let start = usize::try_from(lba).map_err(|_| rkos_fs_fat32::Errno::Inval)? * 512;
        let end = start + 512;
        let target = data.get_mut(start..end).ok_or(rkos_fs_fat32::Errno::Range)?;
        target.copy_from_slice(buf);
        Ok(())
    }
    fn sector_count(&self) -> u64 {
        (self.data.borrow().len() / 512) as u64
    }
    fn flush(&mut self) -> Result<(), rkos_fs_fat32::Errno> {
        Ok(())
    }
}

fn read_chunks(fs: &FatFs, path: &str, chunk: usize, expected: usize) -> usize {
    let ino = fs.lookup(path).unwrap_or_else(|error| panic!("lookup {path}: {error:?}"));
    let stat = fs.stat(ino).unwrap();
    assert_eq!(stat.size as usize, expected, "{path} stat");
    let mut offset = 0usize;
    let mut buffer = vec![0u8; chunk];
    let mut last = 0usize;
    while offset < expected {
        let want = (expected - offset).min(chunk);
        let n = fs
            .read(ino, offset as u64, &mut buffer[..want])
            .unwrap_or_else(|error| panic!("read {path} at {offset}: {error:?}"));
        assert_eq!(n, want, "{path} chunk at {offset} (want {want})");
        offset += n;
        last = n;
    }
    assert_eq!(offset, expected, "{path} total");
    last
}

#[test]
#[ignore]
fn real_showcase_image_reads_last_cluster() {
    let path = std::env::var("RKOS_TEST_IMAGE").unwrap_or_else(|_| "build/showcase-data.img".into());
    let image = fs::read(&path).expect("image");
    assert!(image.len() >= 512);
    let sector = &image[..512];
    let bps = u16::from_le_bytes([sector[11], sector[12]]) as usize;
    let spc = sector[13] as usize;
    eprintln!(
        "real_image: {path} {} bytes, {bps}-byte sectors, {spc} sectors/cluster ({} B clusters)",
        image.len(),
        bps * spc
    );

    let fs = FatFs::new(Box::new(FileDevice::open(&path))).expect("FAT32 mount");
    for (name, size) in [("tobu.gb", 262144usize), ("pokemon-blau-de.gb", 1048576)] {
        let path = format!("/roms/{name}");
        for chunk in [1024usize, 4096] {
            let last = read_chunks(&fs, &path, chunk, size);
            assert!(last > 0);
            eprintln!("{path}: {chunk}-B chunks -> {size}, last {last}");
        }
        let ino = fs.lookup(&path).unwrap();
        let mut tail = vec![0u8; 1024];
        let n = fs.read(ino, (size - 1024) as u64, &mut tail).unwrap();
        assert_eq!(n, 1024, "{path} direct last-1024 read");
        eprintln!("{path}: direct size-1024 -> {n}");
    }
}
